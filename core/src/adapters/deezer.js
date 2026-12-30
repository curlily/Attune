/*
 * Attune adapter for Deezer (the desktop app, an Electron shell around
 * www.deezer.com).
 *
 * This script runs inside the page. All Deezer implementation details stay
 * here; Rust only talks to the shared bridge contract.
 *
 * Written from the code of Deezer's web player (2026-12-29, desktop 8.0.10).
 * Finding the internals was tried in the real app, and loading, queue edits,
 * skips, seeks and song ends in the signed-in app. The internals used:
 *   - `window.dzPlayer`: the queue and playback,
 *   - the event bus (`subscribe`, names under `player`),
 *   - the API client (`callAsync`),
 *   - the Redux store (the user and their settings),
 *   - the availability check (`checkSongAvailable`, optional).
 * All but the first are found at runtime among the modules the player itself
 * imports, by the methods they have, never by a hard-coded module ID. A
 * missing one fails startup with a clear error.
 */
(async () => {
    "use strict";

    // Embeds run in frames of the page, which get this script too. Signed
    // out, the app shows a login page from its own files: no player there.
    if (window.top !== window || window.location?.protocol === "file:") return null;

    const BRIDGE_KEY = "__ATTUNE_BRIDGE_V1__";
    const BRIDGE_VERSION = 1;
    const EVENT_BINDING = "__jamEvent";
    const SERVICE = "Deezer";
    const APP_TIMEOUT_MS = 30_000;
    const SEARCH_TIMEOUT_MS = 12_000;
    const SEARCH_CONCURRENCY = 4;
    const SEARCH_LIMIT = 20;
    // Several events fire for one action; handle the last.
    const EVENT_DEBOUNCE_MS = 150;
    // ... but not for longer than this while they keep coming.
    const EVENT_MAX_WAIT_MS = 1_000;
    // Seeks don't always come with an event we listen to; poll.
    const POSITION_POLL_MS = 500;
    const REMOTE_CHANGE_SUPPRESSION_MS = 300;
    const CHANGE_TIMEOUT_MS = 5_000;
    const TRACK_START_TIMEOUT_MS = 15_000;
    const TRACK_HOLD_STABLE_MS = 500;
    // Deezer drops what it was loading at each seek, so one that is still
    // loading gets time to arrive before the next.
    const TRACK_HOLD_RETRY_MS = 1_000;
    // A song just started isn't started again for this long.
    const START_PATIENCE_MS = 3_000;
    // Waits react to Deezer's events; this is a safety net only (a hidden,
    // silent page runs its timers once a second).
    const FALLBACK_CHECK_MS = 250;
    const POSITION_TOLERANCE_MS = 1_000;
    // Deezer asks for an advertisement before it knows there is one. Only
    // longer than this counts, and an answer that never comes is no advert.
    const AD_GRACE_MS = 2_500;
    const AD_ANSWER_TIMEOUT_MS = 15_000;
    // What is left once a song plays is corrected if it is more than this.
    const FINE_TOLERANCE_MS = 300;
    const FINE_SETTLE_MS = 250;
    const FINE_TRIES = 3;
    const MAX_SEEK_LEAD_MS = 2_000;
    // Deezer takes a seek as a share of the length less one second, so
    // nothing gets closer to a song's end than this.
    const END_MARGIN_MS = 1_000;
    // Between two position reports (about four a second) it plays on.
    const POSITION_CARRY_MS = 500;
    const POSITION_STALE_MS = 2_000;
    // A position jump larger than this is a seek, not playback drift.
    const SEEK_THRESHOLD_MS = 1_500;
    const SETTLE_TIMEOUT_MS = 8_000;
    const SETTLE_STABLE_MS = 1_000;
    const SETTLE_PAUSED_MS = 1_500;
    const RECENT_EVENT_LIMIT = 200;
    const STATION_SONGS = 10;
    const DETAILS_BATCH = 50;
    // The queue from before Attune's reload, and how long it is good for.
    const SAVED_QUEUE_KEY = "__ATTUNE_DZ_QUEUE__";
    const SAVED_QUEUE_MAX_AGE_MS = 60_000;
    const REPEAT_OFF = 0;
    const PUBLIC_API = "https://api.deezer.com";
    // Where Deezer thinks a song was started. One of its own names, whose
    // songs it treats as a plain list (not as a mix or radio).
    const QUEUE_CONTEXT = { ID: "", TYPE: "search_page", CONTEXT_ID: "" };
    // Songs of Deezer's own autoplay carry this one.
    const AUTOPLAY_CONTEXT = "up_next_artist";
    // The events that mean "something changed" (not "position", which fires
    // several times a second and would never let a debounce settle).
    const PLAYER_EVENTS = [
        "play", "playing", "paused", "loading", "seek", "seekCompleted", "track_end", "finishTrackList",
        "tracklist_changed", "changePlayerType", "repeat_changed", "shuffle_changed",
    ];

    const existingBridge = window[BRIDGE_KEY];
    if (existingBridge?.version === BRIDGE_VERSION && existingBridge.ready) {
        existingBridge.sendEvent("Ready");
        return existingBridge;
    }
    if (typeof existingBridge?.dispose === "function") {
        await existingBridge.dispose();
    }

    const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
    const isFn = value => typeof value === "function";

    // ---------------------------------------------------------------------
    // App discovery
    // ---------------------------------------------------------------------

    let player = null; // window.dzPlayer
    let bus = null; // the event bus
    let api = null; // the API client
    let store = null; // the Redux store
    let availability = null; // `checkSongAvailable` (optional)

    /** Hand ourselves webpack's `require`, via the chunk-loading array. */
    function webpackRequire() {
        if (window.__ATTUNE_DZ_REQUIRE) return window.__ATTUNE_DZ_REQUIRE;
        const jsonp = window.webpackJsonpDeezer;
        if (!isFn(jsonp?.push)) return null;
        let required = null;
        try {
            jsonp.push([[`__attune_${Math.random().toString(36).slice(2)}`], {}, require => { required = require; }]);
        } catch {
            return null;
        }
        if (required?.m) window.__ATTUNE_DZ_REQUIRE = required;
        return window.__ATTUNE_DZ_REQUIRE ?? null;
    }

    /**
     * What the player's own module imports. Deezer's `require` keeps its
     * cache to itself, and requiring a module that hasn't run would run it;
     * these have, as the player exists.
     */
    function playerImports(require) {
        const source = Object.values(require.m)
            .map(factory => Function.prototype.toString.call(factory))
            .find(text => /window\.dzPlayer\s*=/.test(text));
        if (!source) return [];
        const ids = new Set(Array.from(source.matchAll(/\b[\w$]+\(\s*["']([^"']+)["']\s*\)/g), match => match[1]));
        const found = [];
        for (const id of ids) {
            if (!Object.hasOwn(require.m, id)) continue;
            try {
                const exports = require(id);
                found.push(exports, ...Object.values(exports ?? {}));
            } catch {
                // Not one of ours.
            }
        }
        return found.filter(value => value != null);
    }

    function discover() {
        const candidate = window.dzPlayer;
        if (!isFn(candidate?.getTrackList) || !isFn(candidate._play) || !isFn(candidate.play) ||
            !isFn(candidate.setTrackList) || !isFn(candidate.removeTracks) || !isFn(candidate.orderTracksByQueueIndex) ||
            !isFn(candidate.setIndexSong) || !isFn(candidate.control?.seek)) return false;
        if (!bus || !api || !store) {
            const require = webpackRequire();
            if (!require) return false;
            const imports = playerImports(require);
            const find = test => imports.find(value => {
                try {
                    return test(value);
                } catch {
                    return false; // a getter threw; not the one we want
                }
            }) ?? null;
            bus = find(value => isFn(value.subscribe) && isFn(value.unsubscribe) && value.player?.tracklist_changed);
            api = find(value => isFn(value.callAsync) && isFn(value.getRequest));
            store = find(value => isFn(value.getState) && isFn(value.dispatch) && value.getState()?.user);
            availability = find(value => isFn(value.checkSongAvailable));
        }
        if (!bus || !api || !store) return false;
        player = candidate;
        return true;
    }

    const user = () => store.getState().user ?? {};
    const signedIn = () => Number(user().id) > 0;

    async function waitForApp() {
        const deadline = performance.now() + APP_TIMEOUT_MS;
        let found = false;
        while (performance.now() < deadline && !disposed) {
            found = found || discover();
            if (found && signedIn() && player.playerLoaded) return;
            await sleep(150);
        }
        if (found && !signedIn()) throw new Error("Sign in to Deezer first");
        throw new Error("Timed out waiting for Deezer's player; this version may not be supported yet");
    }

    // ---------------------------------------------------------------------
    // API helpers
    // ---------------------------------------------------------------------

    class TrackLookupError extends Error {
        constructor(message) {
            super(message);
            this.name = "TrackLookupError";
        }
    }

    function trackUnavailableError(failures) {
        const error = new Error(
            "Track unavailable on Deezer: " + failures.map(failure => failure.error.message).join("; "),
        );
        error.code = "trackUnavailable";
        error.details = { entryIds: failures.map(failure => failure.entry.entryId) };
        return error;
    }

    function withTimeout(promise, message) {
        let timer = null;
        const timeout = new Promise((_, reject) => {
            timer = setTimeout(() => reject(new TrackLookupError(message)), SEARCH_TIMEOUT_MS);
        });
        return Promise.race([Promise.resolve(promise), timeout]).finally(() => clearTimeout(timer));
    }

    /** Call a method of Deezer's own API, as its pages do. */
    function call(method, data) {
        return withTimeout(
            Promise.resolve(api.callAsync({ method, data })).catch(error => {
                throw new TrackLookupError(`Deezer request "${method}" failed (${error?.message ?? error})`);
            }),
            `Deezer took too long to answer "${method}"`,
        );
    }

    // ---------------------------------------------------------------------
    // Track metadata and matching
    // ---------------------------------------------------------------------

    const matcher = globalThis.__ATTUNE_MATCHER__;

    // The session refuses a whole queue over one control character or
    // overlong text, and Deezer plays people's own files too.
    const cleanText = value => Array.from(String(value ?? "").replace(/\p{Cc}+/gu, " ").trim()).slice(0, 120).join("");

    function cleanIsrc(value) {
        const isrc = String(value ?? "").trim();
        return /^[a-z0-9-]{1,32}$/i.test(isrc) ? isrc : null;
    }

    function secondsToMs(value) {
        const seconds = Number(value);
        return Number.isFinite(seconds) && seconds > 0 ? Math.round(seconds * 1_000) : null;
    }

    const coverUrl = md5 => (/^[a-f0-9]{32}$/i.test(String(md5 ?? ""))
        ? `https://cdn-images.dzcdn.net/images/cover/${md5}/500x500-000000-80-0-0.jpg`
        : null);

    function describe({ title, version, artists, isrc, album, duration, cover }) {
        const name = cleanText(title);
        const extra = cleanText(version);
        return {
            title: extra && !name.toLowerCase().includes(extra.toLowerCase()) ? cleanText(`${name} ${extra}`) : name,
            artists: [...new Set(artists.map(cleanText).filter(Boolean))].slice(0, 20),
            isrc: cleanIsrc(isrc),
            album: cleanText(album) || null,
            durationMs: secondsToMs(duration),
            coverUrl: coverUrl(cover),
        };
    }

    /** A track descriptor from a song as the player and its API have it. */
    const descriptorOf = data => describe({
        title: data.SNG_TITLE,
        version: data.VERSION,
        artists: [data.ART_NAME, ...(Array.isArray(data.ARTISTS) ? data.ARTISTS.map(artist => artist?.ART_NAME) : [])],
        isrc: data.ISRC,
        album: data.ALB_TITLE,
        duration: data.DURATION,
        cover: data.ALB_PICTURE,
    });

    /** The same from Deezer's public API, which spells everything differently. */
    const publicDescriptorOf = data => describe({
        title: data.title_short ?? data.title,
        version: data.title_version,
        artists: [data.artist?.name, ...(Array.isArray(data.contributors) ? data.contributors.map(artist => artist?.name) : [])],
        isrc: data.isrc,
        album: data.album?.title,
        duration: data.duration,
        cover: data.md5_image,
    });

    const songId = data => String(data?.SNG_ID ?? "");
    // Songs people uploaded themselves have a negative ID, and only they
    // can play them.
    const isCatalogId = id => /^[1-9]\d*$/.test(id);

    /**
     * The Deezer song ID with the descriptor, so other Deezer listeners play
     * this exact song without a search.
     */
    function withSource(track, data) {
        const id = songId(data);
        return isCatalogId(id) ? { ...track, provider: SERVICE, providerTrackId: id } : track;
    }

    /** Podcasts, live radio and external files aren't songs. */
    const isSong = data =>
        Boolean(data) && data.EPISODE_ID === undefined && !data.LIVE_STREAM && !data.EXTERNAL &&
        Number.isFinite(Number(data.SNG_ID)) && Number(data.SNG_ID) !== 0;

    /**
     * Whether this account can play a song here. Deezer itself plays a
     * song's stand-in (`FALLBACK`) where the song isn't available.
     */
    function playable(data) {
        if (!isSong(data)) return false;
        if (!availability) return true;
        const readable = availability.READABLE ?? 0;
        const check = song => availability.checkSongAvailable(song, user()) === readable;
        return check(data) || (data.FALLBACK != null && typeof data.FALLBACK === "object" && check(data.FALLBACK));
    }

    const resolvedIdCache = new Map(); // matcher key -> song ID
    const songCache = new Map(); // song ID -> its data

    async function searchSongs(query) {
        const body = await call("search.music", { query, start: 0, nb: SEARCH_LIMIT, filter: "ALL", output: "TRACK" });
        const songs = (Array.isArray(body?.data) ? body.data : []).filter(playable);
        for (const data of songs) songCache.set(songId(data), data);
        return songs.map(data => ({ id: songId(data), track: descriptorOf(data) }));
    }

    /**
     * The song with this ISRC, from Deezer's public API (its own web pages
     * may ask it). `null` when there is none or it can't be asked; the text
     * search follows then.
     */
    async function findByIsrc(track) {
        const isrc = matcher.normalizeIsrc(track.isrc);
        if (!isrc) return null;
        try {
            const data = await withTimeout(
                fetch(`${PUBLIC_API}/track/isrc:${encodeURIComponent(isrc)}`, { credentials: "omit" }).then(response => response.json()),
                "Deezer's ISRC lookup timed out",
            );
            if (!data?.id || data.error) return null;
            const hit = matcher.pickByIsrc(track, [{ id: String(data.id), track: publicDescriptorOf(data) }]);
            return hit ? { id: hit.id, readable: data.readable !== false } : null;
        } catch (error) {
            console.warn("[Attune] Deezer's ISRC lookup failed", error?.message ?? error);
            return null;
        }
    }

    /** The Deezer song ID for a descriptor. */
    async function resolveTrack(track) {
        const known = matcher.knownId(track, SERVICE);
        if (known && isCatalogId(known)) return known;

        const key = matcher.cacheKey(track);
        if (resolvedIdCache.has(key)) return resolvedIdCache.get(key);

        const byIsrc = await findByIsrc(track);
        let id = byIsrc?.readable ? byIsrc.id : null;
        if (!id) {
            const found = await matcher.searchText(track, searchSongs, { idOf: candidate => candidate.id });
            // Not available here as it is, but Deezer may have a stand-in.
            id = found?.id ?? byIsrc?.id ?? null;
        }
        if (!id) throw new TrackLookupError(`No matching Deezer track found for "${track.title}"`);
        resolvedIdCache.set(key, id);
        return id;
    }

    // Resolve entries independently, a few at a time. Entries already in the
    // queue (`known`: entryId -> song ID) need no lookup.
    async function resolveEntries(entries, known) {
        const results = new Array(entries.length);
        let next = 0;
        async function worker() {
            while (next < entries.length) {
                const index = next;
                next += 1;
                const entry = entries[index];
                const knownId = known.get(entry.entryId);
                if (knownId) {
                    results[index] = { entry, id: knownId };
                    continue;
                }
                try {
                    results[index] = { entry, id: await resolveTrack(entry.track) };
                } catch (error) {
                    if (!(error instanceof TrackLookupError)) throw error;
                    results[index] = { entry, error };
                }
            }
        }
        await Promise.all(Array.from({ length: Math.min(SEARCH_CONCURRENCY, entries.length) }, worker));
        return results;
    }

    /**
     * What Deezer knows about these songs, by ID. Ones it doesn't return are
     * left out. Batches that load count even if another fails.
     */
    async function loadSongs(ids) {
        const missing = [...new Set(ids)].filter(id => !songCache.has(id));
        const batches = [];
        for (let start = 0; start < missing.length; start += DETAILS_BATCH) {
            batches.push(call("song.getListData", { sng_ids: missing.slice(start, start + DETAILS_BATCH) }));
        }
        const results = await Promise.allSettled(batches);
        for (const { value: body, reason } of results) {
            if (reason) console.warn("[Attune]", reason.message);
            for (const data of Array.isArray(body?.data) ? body.data : []) songCache.set(songId(data), data);
        }
        if (batches.length && missing.length === ids.length && results.every(result => result.status === "rejected")) {
            throw results[0].reason;
        }
        return new Map(ids.filter(id => songCache.has(id)).map(id => [id, songCache.get(id)]));
    }

    // ---------------------------------------------------------------------
    // Queue items
    // ---------------------------------------------------------------------
    //
    // Deezer's queue is a list of `{ data, context }` and an index; songs
    // before the index have played. Moving, removing and shuffling keep these
    // objects, so an entry ID is kept per object. Skipping a group of songs
    // in a mix wraps the same `data` anew, so that is remembered too.

    const entryIdByItem = new WeakMap();
    const entryIdByData = new WeakMap();
    // Autoplay songs that were already current when the session started: what
    // the user was listening to, so theirs to share.
    let adoptedItems = new WeakSet();

    const items = () => player.getTrackList(true);

    function tagItem(item, entryId) {
        entryIdByItem.set(item, entryId);
        entryIdByData.set(item.data, entryId);
    }

    function entryIdOf(item) {
        const own = entryIdByItem.get(item);
        if (own) return own;
        const before = entryIdByData.get(item.data);
        // The same song queued twice may share its data.
        const taken = before && items().some(other => other !== item && entryIdByItem.get(other) === before);
        tagItem(item, before && !taken ? before : crypto.randomUUID());
        return entryIdByItem.get(item);
    }

    const isAutoplayItem = item => item?.context?.TYPE === AUTOPLAY_CONTEXT && !adoptedItems.has(item);

    const playerType = () => player.getPlayerType();
    const inAd = () => ["ads", "triton_ads", "jingle"].includes(playerType());

    function currentIndex() {
        const index = Number(player.getTrackListIndex());
        // During an advertisement Deezer steps back one, to step forward
        // into the song after it.
        return playerType() === "ads" ? index + 1 : index;
    }

    const currentItem = () => items()[currentIndex()] ?? null;

    /** The session queue (current song first): `[{ item, id }]`. */
    function readQueue() {
        const list = items();
        const start = currentIndex();
        const queue = [];
        if (!isSong(list[start]?.data)) return queue;
        for (const item of list.slice(start)) {
            // Autoplay songs sit after the session's queue; stop at the first.
            if (isAutoplayItem(item)) break;
            if (!isSong(item.data) || !cleanText(item.data.SNG_TITLE)) continue;
            queue.push({ item, id: songId(item.data) });
        }
        return queue;
    }

    // ---------------------------------------------------------------------
    // Player state
    // ---------------------------------------------------------------------

    // Deezer reports the position about four times a second. `raw` is what
    // the player had then: it also sets it without a report.
    // `data` is the song it was reported for.
    let clock = { ms: 0, raw: 0, at: 0, moving: false, data: null };
    // The song in Deezer's audio element. The queue's current song isn't
    // loaded until it plays, and one that is loaded isn't loaded again: then
    // Deezer ignores the position it is started with.
    let loadedId = null;
    // A song is on its way: Deezer says "not playing" meanwhile.
    let startingUntil = 0;
    let leftItem = null; // the song that was current as Deezer moved on
    // The session's last song, played to its end. Deezer rewinds it.
    let endedItem = null;

    const isPlaying = () => Boolean(player.isPlaying());
    const isMoving = () => isPlaying() && clock.moving && Date.now() - clock.at < POSITION_STALE_MS;
    const isLoaded = item => Boolean(item) && loadedId === songId(item.data);
    const canSeek = () => player.control.canSeek?.() !== false;

    function isStarting() {
        if (isMoving()) startingUntil = 0;
        return Date.now() < startingUntil;
    }

    function positionMs() {
        const raw = Number(player.getPosition()) || 0;
        if (endedItem && endedItem === currentItem() && !isPlaying()) return durationMs() ?? 0;
        if (raw !== clock.raw) return Math.max(0, Math.round(raw * 1_000));
        // Still the last song's: the one that follows it has only begun.
        if (clock.data && clock.data !== currentItem()?.data) return 0;
        const carried = isMoving() ? Math.min(POSITION_CARRY_MS, Date.now() - clock.at) : 0;
        return Math.max(0, Math.round(clock.ms + carried));
    }

    // What the audio element says the loaded song's length is. Seeks go by
    // it, and the listed length can be off (a preview's is, by far).
    let loadedDurationMs = null;

    function durationMs(item = currentItem()) {
        return (isLoaded(item) ? loadedDurationMs : null) ?? secondsToMs(item?.data?.DURATION);
    }

    function onDuration(_event, seconds) {
        loadedDurationMs = secondsToMs(seconds) ?? loadedDurationMs;
    }

    function onPosition(_event, seconds) {
        const ms = Number(seconds) * 1_000;
        if (!Number.isFinite(ms)) return;
        const now = Date.now();
        // Queue changes repeat the position they found.
        const data = currentItem()?.data ?? null;
        if (ms === clock.ms && data === clock.data && now - clock.at < POSITION_STALE_MS) {
            clock.raw = Number(seconds);
            return;
        }
        const step = ms - clock.ms;
        // Deezer loads the next song ahead, and says "loading" and "position
        // 0" while the last one is still current (recorded live, 2026-12-30).
        // So a current song that plays on from its start is the loaded one.
        // Missed, a seek tried to load it again, which Deezer ignores: up to
        // 30 s of waiting.
        if (step > 0 && ms < POSITION_STALE_MS && data && data === clock.data && isPlaying()) loadedId = songId(data);
        clock = { ms, raw: Number(seconds), at: now, moving: step > 0 && step < POSITION_STALE_MS, data };
    }

    function onSeekCompleted(_event, seconds) {
        const ms = Number(seconds) * 1_000;
        if (!Number.isFinite(ms)) return;
        endedItem = null;
        clock = { ms, raw: Number(player.getPosition()) || 0, at: Date.now(), moving: false, data: currentItem()?.data ?? null };
    }

    function onLoading() {
        const item = currentItem();
        if (!item) return;
        loadedId = songId(item.data);
        loadedDurationMs = null;
    }

    function onStart() {
        startingUntil = Date.now() + CHANGE_TIMEOUT_MS;
        endedItem = null;
    }

    function onLeave() {
        leftItem = currentItem();
    }

    function onTrackEnd() {
        onLeave();
        clock = { ...clock, moving: false };
        onStart();
    }

    /**
     * After its last song Deezer goes back to the first one, paused. For the
     * session its last song is over, so stay on that, at its end.
     */
    function onFinishTrackList() {
        startingUntil = 0;
        const last = leftItem;
        leftItem = null;
        const index = items().indexOf(last);
        if (!sessionSettings || index < 0) return;
        endedItem = last;
        if (currentItem() === last) return;
        player.setIndexSong(index);
        Promise.resolve(player.playTrackAtIndex(index, false)).catch(() => {});
    }

    const ownListeners = {
        position: onPosition,
        seekCompleted: onSeekCompleted,
        loading: onLoading,
        duration: onDuration,
        play: onStart,
        track_end: onTrackEnd,
        trackSkipped: onLeave,
        finishTrackList: onFinishTrackList,
        seek: () => {
            if (applying === 0 && Date.now() >= suppressLocalChangesUntil) userSeeked = true;
        },
    };

    function listen(listeners) {
        const bound = Object.entries(listeners).filter(([name]) => bus.player[name]);
        for (const [name, callback] of bound) bus.subscribe(bus.player[name], callback);
        return () => {
            for (const [name, callback] of bound) bus.unsubscribe(bus.player[name], callback);
        };
    }

    function stateFromQueue(queue) {
        if (!queue.length) {
            return {
                queue: [],
                currentEntryId: null,
                playback: { isPlaying: false, positionMs: 0, positionCapturedAtMs: Date.now() },
            };
        }
        return {
            queue: queue.map(({ item }) => ({
                entryId: entryIdOf(item),
                track: withSource(descriptorOf(item.data), item.data),
            })),
            currentEntryId: entryIdOf(queue[0].item),
            playback: {
                // An advertisement holds the song it plays before, and a song
                // that is loading isn't one the user paused.
                isPlaying: adActive() || isPlaying() || isStarting(),
                positionMs: adActive() ? 0 : positionMs(),
                positionCapturedAtMs: Date.now(),
            },
        };
    }

    function getState() {
        return stateFromQueue(readQueue());
    }

    const trackLoading = () => isStarting() || (isPlaying() && !isMoving());

    // ---------------------------------------------------------------------
    // Applying changes: suppression, watching and waiting
    // ---------------------------------------------------------------------

    let applying = 0;
    let suppressLocalChangesUntil = 0;
    let applyChain = Promise.resolve();

    // Whether the session has the current song playing, while a change that
    // leaves the song alone is applied and just after: { entryId, isPlaying }.
    let sessionPlay = null;

    /**
     * What the player should show after a change, so that the user's own
     * press of play or pause at that moment stands out. Verified live
     * (2026-12-30): pressed just before someone's seek arrived, a pause
     * became part of the baseline unshared, and the session played on. Null
     * when the change may move to another song, which can stop by itself.
     */
    function sessionPlayAfter(operation) {
        const entryId = baseline?.currentEntryId;
        if (!operation || entryId == null) return null;
        try {
            if (getState().currentEntryId !== entryId) return null;
        } catch {
            return null;
        }
        switch (operation.type) {
            case "playback.setPlaying":
                return { entryId, isPlaying: Boolean(operation.isPlaying) };
            case "playback.seek":
            case "queue.insert":
            case "queue.move":
            case "queue.remove":
                return { entryId, isPlaying: baseline.playback.isPlaying };
            default:
                return null;
        }
    }

    /** Leave the user's press out of the baseline: it is shared after the change. */
    function keepSessionPlay() {
        if (!sessionPlay || baseline?.currentEntryId !== sessionPlay.entryId ||
            baseline.playback.isPlaying === sessionPlay.isPlaying) {
            return;
        }
        baseline = { ...baseline, playback: { ...baseline.playback, isPlaying: sessionPlay.isPlaying } };
        scheduleEmit();
    }

    /** Not if a play or pause was refused or timed out: that isn't the user's press. */
    function tookEffect(operation) {
        if (operation.type !== "playback.setPlaying") return true;
        try {
            return getState().playback.isPlaying === Boolean(operation.isPlaying);
        } catch {
            return false;
        }
    }

    function asRemoteChange(action, operation = null) {
        const run = applyChain.then(async () => {
            applying += 1;
            sessionPlay = null;
            try {
                const expected = sessionPlayAfter(operation);
                const result = await action();
                if (expected && tookEffect(operation)) sessionPlay = expected;
                return result;
            } finally {
                applying -= 1;
                suppressLocalChangesUntil = Date.now() + REMOTE_CHANGE_SUPPRESSION_MS;
                rebase();
                setTimeout(() => {
                    if (unsubscribe) noteInterruption();
                }, 0);
            }
        });
        applyChain = run.catch(() => {});
        return run;
    }

    /**
     * Call `check` (in a microtask) whenever the player may have changed,
     * plus a fallback timer. `position`: also as the song plays on.
     */
    function watchPlayer(check, { position = true } = {}) {
        let scheduled = false;
        let stopped = false;
        let fallback = null;
        const schedule = () => {
            if (scheduled || stopped) return;
            scheduled = true;
            Promise.resolve().then(() => {
                scheduled = false;
                if (!stopped) check();
            });
        };
        const names = position ? [...PLAYER_EVENTS, "position"] : PLAYER_EVENTS;
        const stopListening = listen(Object.fromEntries(names.map(name => [name, schedule])));
        const poll = () => {
            schedule();
            fallback = setTimeout(poll, FALLBACK_CHECK_MS);
        };
        fallback = setTimeout(poll, FALLBACK_CHECK_MS);
        return () => {
            stopped = true;
            clearTimeout(fallback);
            stopListening();
        };
    }

    function waitFor(condition, timeoutMs = CHANGE_TIMEOUT_MS) {
        return new Promise(resolve => {
            let done = false;
            let timer = null;
            let stop = () => {};
            const holds = () => {
                try {
                    return Boolean(condition());
                } catch {
                    return false;
                }
            };
            const finish = value => {
                if (done) return;
                done = true;
                clearTimeout(timer);
                stop();
                resolve(value);
            };
            if (holds()) return finish(true);
            stop = watchPlayer(() => {
                if (holds()) finish(true);
            });
            timer = setTimeout(() => finish(holds()), timeoutMs);
        });
    }

    function waitUntilQuiet(key, quietMs, timeoutMs) {
        const deadline = Date.now() + timeoutMs;
        return new Promise(resolve => {
            let last = key();
            let since = Date.now();
            let done = false;
            let timer = null;
            let stop = () => {};
            const finish = () => {
                if (done) return;
                done = true;
                clearTimeout(timer);
                stop();
                resolve();
            };
            const check = () => {
                if (done) return;
                const now = Date.now();
                const value = key();
                if (value !== last) {
                    last = value;
                    since = now;
                }
                const left = Math.min(quietMs - (now - since), deadline - now);
                if (left <= 0) return finish();
                clearTimeout(timer);
                timer = setTimeout(check, left);
            };
            stop = watchPlayer(check);
            check();
        });
    }

    function holdUntil({ timeoutMs, stableMs, matches, correct, abort = () => false }) {
        const deadline = Date.now() + timeoutMs;
        return new Promise((resolve, reject) => {
            let matchingSince = null;
            let lastCorrected = 0;
            let done = false;
            let timer = null;
            let stop = () => {};
            const finish = (error, value) => {
                if (done) return;
                done = true;
                clearTimeout(timer);
                stop();
                if (error) reject(error);
                else resolve(value);
            };
            const check = () => {
                if (done) return;
                const now = Date.now();
                if (now >= deadline) return finish(null, false);
                try {
                    if (abort()) return finish(null, false);
                    if (matches()) {
                        matchingSince ??= now;
                        if (now - matchingSince >= stableMs) return finish(null, true);
                    } else {
                        matchingSince = null;
                        if (now - lastCorrected >= TRACK_HOLD_RETRY_MS && correct()) lastCorrected = now;
                    }
                } catch (error) {
                    return finish(error);
                }
                const wait = matchingSince != null
                    ? stableMs - (now - matchingSince)
                    : TRACK_HOLD_RETRY_MS - (now - lastCorrected);
                clearTimeout(timer);
                timer = setTimeout(check, Math.max(1, Math.min(wait, deadline - now)));
            };
            stop = watchPlayer(check);
            check();
        });
    }

    // ---------------------------------------------------------------------
    // Playback actions
    // ---------------------------------------------------------------------

    /** Seek in the loaded song. Deezer takes a share of its length less a second. */
    function seekTo(ms) {
        const span = (durationMs() ?? 0) - END_MARGIN_MS;
        if (span > 0) player.control.seek(Math.max(0, Math.min(1, ms / span)));
    }

    /** `ms`, but no closer to the song's end than a seek can get. */
    function reachable(item, ms) {
        const duration = durationMs(item);
        return Math.max(0, duration ? Math.min(ms, Math.max(0, duration - END_MARGIN_MS)) : ms);
    }

    function pressPause() {
        startingUntil = 0;
        player.control.pause();
    }

    async function setPlaying(wanted) {
        const want = Boolean(wanted);
        const item = currentItem();
        if (!item || adActive()) return;
        if (isPlaying() === want && !(isStarting() && !want)) return;
        if (!want) {
            // Also a song that is only about to start.
            await holdUntil({
                timeoutMs: CHANGE_TIMEOUT_MS,
                stableMs: isPlaying() ? 0 : TRACK_HOLD_STABLE_MS,
                matches: () => !isPlaying() && !isStarting(),
                correct: () => {
                    pressPause();
                    return true;
                },
            });
            return;
        }
        if (!isLoaded(item)) {
            await startItem(item, { isPlaying: true, positionMs: positionMs() }, Date.now());
            return;
        }
        player.control.play();
        await waitFor(isPlaying, 2_000);
    }

    async function seek(targetMs) {
        if (!Number.isFinite(targetMs) || targetMs < 0) {
            throw new TypeError("positionMs must be a non-negative number");
        }
        const item = currentItem();
        if (!item || adActive()) return;
        const calledAt = Date.now();
        const playing = isPlaying();
        const target = reachable(item, targetMs);
        if (!canSeek()) {
            // Not worth ending a mix for: lining up after a pause.
            if (Math.abs(positionMs() - target) > SEEK_THRESHOLD_MS) await leaveMix(item, { isPlaying: playing, positionMs: target }, calledAt);
            return;
        }
        if (!isLoaded(item)) {
            // Nothing to seek in yet: load it there, as it was.
            await startItem(item, { isPlaying: playing, positionMs: target }, calledAt);
            return;
        }
        seekTo(target + (playing ? seekLeadMs : 0));
        await waitFor(() => Math.abs(positionMs() - target) <= SEEK_THRESHOLD_MS, 2_000);
        if (playing) await lineUp(item, () => target + Date.now() - calledAt, true);
    }

    // How far a seek in a playing song falls short, as last measured.
    let seekLeadMs = 0;

    /**
     * Line a playing song up with `target()`. A song says it plays while its
     * first seconds still load, and a seek costs time too, so aim ahead by
     * what the last one fell short, and look again. `sought`: it was already
     * sent to the target.
     */
    async function lineUp(item, target, sought = false) {
        const here = () => currentItem() === item && isPlaying() && !adActive();
        for (let tries = 0; ; tries += 1) {
            const from = positionMs();
            await waitFor(() => !here() || (isMoving() && positionMs() - from >= FINE_SETTLE_MS), 2_000);
            if (!here() || !canSeek() || tries >= FINE_TRIES) return;
            const wanted = target();
            if (wanted > reachable(item, wanted)) return; // it is ending
            const behind = wanted - positionMs();
            if (Math.abs(behind) <= FINE_TOLERANCE_MS) return;
            if (sought || tries > 0) seekLeadMs = Math.max(0, Math.min(MAX_SEEK_LEAD_MS, seekLeadMs + behind));
            seekTo(target() + seekLeadMs);
        }
    }

    const targetOf = (item, playback, calledAt) => () => reachable(item, playback.isPlaying
        ? (playback.positionMs ?? 0) + Date.now() - calledAt
        : playback.positionMs ?? 0);

    /**
     * Bring the current song to the session's position and play state, and
     * hold it there until it stays put.
     */
    async function holdPlayback(item, playback, calledAt, { timeoutMs = CHANGE_TIMEOUT_MS, startedAt = 0 } = {}) {
        if (!playback) return;
        if (!isLoaded(item) && !startedAt) {
            await startItem(item, playback, calledAt);
            return;
        }
        const want = Boolean(playback.isPlaying);
        const target = targetOf(item, playback, calledAt);
        const offTarget = () => canSeek() && Math.abs(positionMs() - target()) > POSITION_TOLERANCE_MS;
        let sought = false;
        const held = await holdUntil({
            timeoutMs,
            stableMs: TRACK_HOLD_STABLE_MS,
            // Nothing moves during an advertisement; the runtime rejoins after.
            abort: () => adBreakRuns() || currentItem() !== item,
            matches: () => isPlaying() === want && (!want || isMoving()) && !offTarget(),
            correct: () => {
                if (adActive()) return false;
                // Still loading: a second start would only begin again.
                if (want && !isMoving() && Date.now() - startedAt < START_PATIENCE_MS) return false;
                if (isPlaying() !== want) {
                    if (want) player.control.play();
                    else pressPause();
                }
                if (offTarget()) {
                    seekTo(target() + (want ? seekLeadMs : 0));
                    sought = want;
                }
                return true;
            },
        });
        if (held && want) await lineUp(item, target, sought);
    }

    /**
     * Make a song in the queue the current one, at `playback`. Paused, it is
     * loaded there without a sound.
     */
    async function startItem(item, playback, calledAt) {
        const index = items().indexOf(item);
        if (index < 0) throw new Error("The song is no longer in Deezer's queue");
        const want = Boolean(playback.isPlaying);
        const target = targetOf(item, playback, calledAt);
        const wasLoaded = isLoaded(item);
        if (!want && (isPlaying() || isStarting())) {
            pressPause();
            // Deezer learns of the pause from the audio element. Loading the
            // next song before that loses it: then it "plays" forever, and
            // no other pause changes that (seen live).
            await waitFor(() => !isPlaying(), 2_000);
        }
        player.setIndexSong(index);
        clock = { ...clock, moving: false };
        const startedAt = Date.now();
        await player._play(want, !want, { offset: target() / 1_000, sync: false });
        if (!want) startingUntil = 0;
        // The same song again plays on where it was, whatever it says.
        if (wasLoaded && canSeek()) seekTo(target());
        // One loaded ahead may start without saying it loads.
        const started = () => want && currentItem() === item && isMoving() &&
            Math.abs(positionMs() - target()) <= POSITION_TOLERANCE_MS;
        await waitFor(() => isLoaded(item) || started() || adBreakRuns(), TRACK_START_TIMEOUT_MS);
        if (started()) loadedId = songId(item.data);
        await holdPlayback(item, playback, calledAt, { timeoutMs: TRACK_START_TIMEOUT_MS, startedAt });
    }

    const queueContext = () => ({ ...QUEUE_CONTEXT });

    /**
     * Replace the whole queue with one song and start it. False when Deezer
     * wouldn't take it, which leaves the queue as it was.
     */
    async function replaceAndStart(data, entryId, playback, calledAt) {
        if (!(await player.hasValidLicense())) {
            throw new Error("Deezer couldn't confirm the account; check its window");
        }
        const wasMuted = Boolean(player.isMuted?.());
        const taken = await player.play({
            data: [{ ...data }],
            index: 0,
            id: songId(data),
            type: "track",
            context: queueContext(),
            autoplay: false,
            radio: false,
            total: 1,
            saveCurrentTrackList: false,
            sync: false,
        });
        const item = items()[0];
        if (taken === false || items().length !== 1 || !matchesId(item, songId(data))) return false;
        // A new list turns the sound back on.
        if (wasMuted && !player.isMuted()) player.control.mute(true);
        // A mix has neither, and leaves them set for the list after it.
        if (sessionSettings) turnOffRepeatAndShuffle();
        tagItem(item, entryId);
        await startItem(item, playback ?? { isPlaying: true, positionMs: 0 }, calledAt);
        return true;
    }

    /**
     * Deezer refuses seeks in a mix such as Flow (seen live, 2026-12-30: 64 s
     * behind until the next song). So put its songs in the queue as a plain
     * list, where a seek works. Deezer adds no more to it from then on.
     */
    async function leaveMix(item, playback, calledAt) {
        if (playerType() !== "radio") return;
        const rest = readQueue().slice(1).map(asWanted);
        if (await replaceAndStart(item.data, entryIdOf(item), playback, calledAt)) writeUpcoming(rest);
    }

    const matchesId = (item, id) => songId(item?.data) === id || String(item?.data?.SNG_ID_ORIGIN ?? "") === id;

    /** Put songs in the queue at `index`; what Deezer won't play it leaves out. */
    function insertSongs(songs, index) {
        const before = items().length;
        player.setTrackList({
            data: songs.map(song => ({ ...song.data })),
            context: queueContext(),
            caller: "player", // without a message on screen
            notify: false,
            insertIndex: index,
            // Otherwise the current song's position reads 0 from here on.
            offset: player.getPosition(),
        }, true, false);
        const added = items().slice(index, index + items().length - before);
        for (const song of songs) {
            if (added.length && matchesId(added[0], song.id)) tagItem(added.shift(), song.entryId);
        }
    }

    const queueIndexOf = item => /(?:^|,)queue_index=(\d+)/.exec(String(item.context?.CONTEXT_ID ?? ""))?.[1] ?? null;

    /**
     * Make `wanted` (`{ entryId, id, data }`) everything after the current
     * song, which plays on. Songs already there are kept. Returns the entry
     * IDs Deezer wouldn't take.
     */
    function writeUpcoming(wanted) {
        const current = currentIndex();
        if (!items()[current] || inAd()) return [];
        const upcoming = () => items().slice(current + 1);
        const wantedIds = new Set(wanted.map(song => song.entryId));
        const kept = new Set();
        upcoming().forEach(item => {
            if (!isAutoplayItem(item) && wantedIds.has(entryIdOf(item))) kept.add(item);
        });
        // From the end, so the places before stay the same.
        for (let end = items().length - 1; end > current; end -= 1) {
            if (kept.has(items()[end])) continue;
            let start = end;
            while (start - 1 > current && !kept.has(items()[start - 1])) start -= 1;
            player.removeTracks(start, end - start + 1);
            end = start;
        }

        const there = new Set(upcoming().map(entryIdOf));
        const fresh = wanted.filter(song => !there.has(song.entryId) && song.data);
        if (fresh.length) {
            const first = wanted.indexOf(fresh[0]);
            const together = fresh.every((song, offset) => wanted[first + offset] === song);
            insertSongs(fresh, together ? Math.min(current + 1 + first, items().length) : items().length);
        }

        const byEntry = new Map(upcoming().map(item => [entryIdOf(item), item]));
        const ordered = wanted.map(song => byEntry.get(song.entryId)).filter(Boolean);
        const inOrder = () => upcoming().every((item, index) => item === ordered[index]);
        if (!inOrder()) {
            const order = [...items().slice(0, current + 1), ...ordered].map(queueIndexOf);
            if (!order.includes(null) && new Set(order).size === order.length) player.orderTracksByQueueIndex(order);
            if (!inOrder()) throw new Error("Deezer didn't take the new queue order");
        }
        // Deezer loads the rest of a long list on play while it has fewer
        // songs than this.
        player.setNbSongsTotal?.(player.getNbSongs());
        return wanted.filter(song => !byEntry.has(song.entryId)).map(song => song.entryId);
    }

    /** Nothing left to play. */
    function unload() {
        pressPause();
        player.setEmptyPlayer();
        // It would play on: emptying the queue doesn't stop the sound.
        player.trigger("audioPlayer_stop", [false]);
    }

    const asWanted = ({ item, id }) => ({ entryId: entryIdOf(item), id, data: item.data });
    const knownIds = (queue = readQueue()) => new Map(queue.map(({ item, id }) => [entryIdOf(item), id]));

    /**
     * Load `entries` (current first). Resolves to `{ unavailableEntryIds }`:
     * an upcoming entry without a playable match is left out and reported; if
     * the current entry has no match, nothing changes and a `trackUnavailable`
     * error is thrown. The current song starts first and the rest is looked
     * up meanwhile (lookups don't touch the queue).
     */
    async function loadQueue(entries, playback, calledAt = Date.now()) {
        if (!Array.isArray(entries)) throw new TypeError("Queue entries must be an array");
        if (entries.length === 0) {
            unload();
            return { unavailableEntryIds: [] };
        }
        if (player.isLimited?.()) throw new Error("This Deezer account only plays 30 seconds of each song");

        const existing = readQueue();
        const known = knownIds(existing);
        const queued = existing.find(({ item }) => entryIdOf(item) === entries[0].entryId);
        const [current] = await resolveEntries([entries[0]], known);
        if (current.error) throw trackUnavailableError([current]);
        const cannotPlay = () => trackUnavailableError([{
            entry: current.entry,
            error: new TrackLookupError(`"${current.entry.track.title}" can't be played on Deezer`),
        }]);
        const data = queued ? null : (await loadSongs([current.id])).get(current.id);
        if (!queued && !playable(data)) throw cannotPlay();

        const lookups = resolveEntries(entries.slice(1), known);
        lookups.catch(() => {});

        if (queued && queued.item === currentItem()) {
            // Already current: keep it, line up the playback if asked.
            if (playback) await holdPlayback(queued.item, playback, calledAt);
        } else if (queued) {
            await startItem(queued.item, playback ?? { isPlaying: true, positionMs: 0 }, calledAt);
        } else if (!(await replaceAndStart(data, current.entry.entryId, playback, calledAt))) {
            // Refused for an advertisement: the runtime rejoins after it.
            if (adActive()) return { unavailableEntryIds: [] };
            throw cannotPlay();
        }

        const rest = await lookups;
        const unavailable = rest.filter(result => result.error).map(result => result.entry.entryId);
        const found = rest.filter(result => !result.error);
        const songs = await loadSongs(found.filter(result => !known.has(result.entry.entryId)).map(result => result.id))
            .catch(error => {
                console.warn("[Attune]", error.message);
                return new Map();
            });
        const wanted = [];
        for (const { entry, id } of found) {
            const song = songs.get(id);
            if (known.has(entry.entryId)) {
                const before = existing.find(({ item }) => entryIdOf(item) === entry.entryId);
                wanted.push({ entryId: entry.entryId, id, data: before.item.data });
            } else if (playable(song)) wanted.push({ entryId: entry.entryId, id, data: song });
            else unavailable.push(entry.entryId);
        }

        // The song may have ended during the lookups; then the queue moved on
        // and the session's own advance follows, so don't rewrite it.
        const now = currentItem();
        if (now && entryIdOf(now) === current.entry.entryId) unavailable.push(...writeUpcoming(wanted));
        return { unavailableEntryIds: unavailable };
    }

    // ---------------------------------------------------------------------
    // Session operations
    // ---------------------------------------------------------------------

    function startOf(entries, currentEntryId) {
        const start = currentEntryId == null ? 0 : entries.findIndex(entry => entry.entryId === currentEntryId);
        if (start < 0) throw new Error(`Current queue entry was not found: ${currentEntryId}`);
        return entries.slice(start);
    }

    function applySnapshot(nextState) {
        if (!nextState || !Array.isArray(nextState.queue) || !nextState.playback) {
            throw new TypeError("Invalid Attune music state");
        }
        const calledAt = Date.now();
        return asRemoteChange(() => loadQueue(startOf(nextState.queue, nextState.currentEntryId), nextState.playback, calledAt));
    }

    async function prefetch(entries) {
        if (!Array.isArray(entries)) throw new TypeError("Queue entries must be an array");
        const results = await resolveEntries(entries, knownIds());
        // Keep what is known about the songs too, so loading them later is quick.
        await loadSongs(results.filter(result => !result.error).map(result => result.id)).catch(() => {});
        return { unavailableEntryIds: results.filter(result => result.error).map(result => result.entry.entryId) };
    }

    function applyOperation(operation) {
        if (!operation || typeof operation.type !== "string") {
            throw new TypeError("Invalid Attune operation");
        }
        const calledAt = Date.now();
        return asRemoteChange(() => applyOperationNow(operation, calledAt), operation);
    }

    async function applyOperationNow(operation, calledAt) {
        const done = { unavailableEntryIds: [] };
        const fromStart = { isPlaying: true, positionMs: 0 };
        const queue = readQueue();
        const indexOf = entryId => queue.findIndex(({ item }) => entryIdOf(item) === entryId);

        switch (operation.type) {
            case "queue.replace": {
                const entries = startOf(operation.entries ?? [], operation.currentEntryId);
                const sameCurrent = entries.length > 0 && queue.length > 0 && indexOf(entries[0].entryId) === 0;
                const startAt = operation.playback
                    ? { isPlaying: Boolean(operation.playback.isPlaying), positionMs: operation.playback.positionMs ?? 0 }
                    : fromStart;
                return loadQueue(entries, sameCurrent ? null : startAt, calledAt);
            }

            case "queue.insert": {
                const { entry } = operation;
                const index = Math.max(0, Math.min(operation.index, queue.length));
                const [found] = await resolveEntries([entry], new Map());
                const data = found.error ? null : (await loadSongs([found.id])).get(found.id);
                if (!playable(data)) return { unavailableEntryIds: [entry.entryId] };
                const song = { entryId: entry.entryId, id: found.id, data };
                if (index === 0) {
                    // A new current song: start it, keep the rest after it.
                    const rest = queue.map(asWanted);
                    if (!(await replaceAndStart(data, entry.entryId, fromStart, calledAt))) {
                        return adActive() ? done : { unavailableEntryIds: [entry.entryId] };
                    }
                    writeUpcoming(rest);
                    return done;
                }
                // Read again: the song may have moved on during the lookup.
                const upcoming = readQueue().slice(1).map(asWanted);
                upcoming.splice(Math.min(index - 1, upcoming.length), 0, song);
                return { unavailableEntryIds: writeUpcoming(upcoming).filter(id => id === entry.entryId) };
            }

            case "queue.remove": {
                const index = indexOf(operation.entryId);
                if (index < 0) throw new Error(`Queue entry not found: ${operation.entryId}`);
                if (index > 0) {
                    writeUpcoming(queue.slice(1).filter((_, at) => at !== index - 1).map(asWanted));
                    return done;
                }
                // Removing the current song: move on to the next, or unload.
                if (queue.length === 1) {
                    unload();
                    return done;
                }
                const removed = queue[0].item;
                await startItem(queue[1].item, { isPlaying: getState().playback.isPlaying, positionMs: 0 }, calledAt);
                const left = items().indexOf(removed);
                if (left >= 0 && left < currentIndex() && !inAd()) player.removeTracks(left, 1);
                return done;
            }

            case "queue.move": {
                const from = indexOf(operation.entryId);
                if (from < 0) throw new Error(`Queue entry not found: ${operation.entryId}`);
                if (operation.toIndex < 0 || operation.toIndex >= queue.length) {
                    throw new RangeError("Queue index is out of range");
                }
                const moved = [...queue];
                moved.splice(operation.toIndex, 0, ...moved.splice(from, 1));
                if (moved[0] === queue[0]) {
                    writeUpcoming(moved.slice(1).map(asWanted));
                    return done;
                }
                // The current song changed: start the new first one. The
                // others follow it; those before it in Deezer's list as new.
                const rest = moved.slice(1).map(asWanted);
                await startItem(moved[0].item, fromStart, calledAt);
                const old = new Set(rest.map(song => song.entryId));
                for (let index = currentIndex() - 1; index >= 0 && !inAd(); index -= 1) {
                    if (old.has(entryIdOf(items()[index]))) player.removeTracks(index, 1);
                }
                writeUpcoming(rest);
                return done;
            }

            case "playback.select":
            case "playback.advance": {
                const targetId = operation.entryId ?? operation.targetEntryId;
                const index = indexOf(targetId);
                if (index < 0) throw new Error(`Playback target is not in the queue: ${targetId}`);
                const wanted = { isPlaying: operation.isPlaying ?? true, positionMs: operation.positionMs ?? 0 };
                // Already current (a song end reaches every client): line up only.
                if (index === 0) await holdPlayback(queue[0].item, wanted, calledAt);
                else await startItem(queue[index].item, wanted, calledAt);
                return done;
            }

            case "playback.seek": {
                if (indexOf(operation.entryId) !== 0) {
                    throw new Error("Cannot seek a track that is not currently playing");
                }
                await seek(operation.positionMs);
                return done;
            }

            case "playback.setPlaying": {
                await setPlaying(Boolean(operation.isPlaying));
                return done;
            }

            default:
                throw new Error(`Unsupported Attune operation: ${operation.type}`);
        }
    }

    /**
     * Put back what was in the queue before the reload Attune attached with
     * (see deezer_before_reload.js), playing on if it played.
     */
    async function restoreQueue() {
        const text = window.sessionStorage?.getItem(SAVED_QUEUE_KEY);
        if (!text) return;
        window.sessionStorage.removeItem(SAVED_QUEUE_KEY);
        const saved = JSON.parse(text);
        // The user was quicker, or it is from another time.
        if (Date.now() - saved.at > SAVED_QUEUE_MAX_AGE_MS || isPlaying() || inAd()) return;

        player.setPlayerType(saved.type);
        player.setTrackList({
            data: saved.items.map(item => item.data),
            context: queueContext(),
            index: saved.index,
            autoplay: false,
            sync: false,
            caller: "player",
            notify: false,
        }, false, false);
        if (saved.listType) player.setTrackListType?.(saved.listType);
        const list = items();
        if (list.length === saved.items.length) {
            // Where each song came from, and its place for reordering.
            list.forEach((item, index) => { item.context = { ...saved.items[index].context }; });
        }
        const current = list[saved.index];
        if (saved.type !== "radio") {
            if (saved.repeat !== Number(player.repeat)) setRepeat(saved.repeat);
            if (saved.shuffle && !player.shuffle) {
                const order = list.map(queueIndexOf);
                setShuffle(true);
                if (!order.includes(null)) player.orderTracksByQueueIndex(order);
            }
        }
        if (saved.muted && !player.isMuted()) player.control.mute(true);
        if (!current || (!saved.isPlaying && !saved.positionMs)) return;
        await startItem(current, { isPlaying: saved.isPlaying, positionMs: saved.positionMs }, Date.now());
    }

    // ---------------------------------------------------------------------
    // Neutral state and session settings
    // ---------------------------------------------------------------------

    let sessionSettings = null;
    let reportedAutoplay = null;

    function settle({ pause = true } = {}) {
        return asRemoteChange(async () => {
            const key = () => JSON.stringify([readQueue().map(({ item }) => entryIdOf(item)), isPlaying()]);
            await waitUntilQuiet(key, SETTLE_STABLE_MS, SETTLE_TIMEOUT_MS);
            if (!pause) return;
            await holdUntil({
                timeoutMs: CHANGE_TIMEOUT_MS,
                stableMs: SETTLE_PAUSED_MS,
                matches: () => !isPlaying(),
                correct: () => {
                    pressPause();
                    return true;
                },
            });
        });
    }

    // Deezer's own autoplay ("up next") is the user's setting; a session only
    // reads it, and reports its changes.
    const autoplayOn = () => Boolean(user().hasUpNext);

    // In a mix neither can be switched, though both stay set for the next
    // list; then they are set without Deezer's own function.
    function setRepeat(mode) {
        if (player.control.setRepeat(mode, { sync: false }) !== true) player.repeat = mode;
    }

    function setShuffle(on) {
        player.control.setShuffle(on);
        if (Boolean(player.shuffle) !== on) player.shuffle = on;
    }

    function turnOffRepeatAndShuffle() {
        if (Number(player.repeat) !== REPEAT_OFF) setRepeat(REPEAT_OFF);
        if (player.shuffle) setShuffle(false);
    }

    function keepSessionSettings({ fromUser = false } = {}) {
        const autoplay = autoplayOn();
        if (autoplay !== reportedAutoplay) {
            reportedAutoplay = autoplay;
            sendEvent("Autoplay", { enabled: autoplay });
        }
        // Repeat belongs to the session: a press here is reported and
        // Deezer's own repeat is switched off, so it doesn't also loop.
        if (Number(player.getRepeat()) !== REPEAT_OFF) {
            if (fromUser) sendOperation({ type: "playback.setRepeat", mode: "one" });
            setRepeat(REPEAT_OFF);
        }
    }

    function prepareForSession() {
        return asRemoteChange(async () => {
            const previous = {
                autoplay: autoplayOn(),
                repeatMode: Number(player.repeat) || REPEAT_OFF,
                shuffle: Boolean(player.shuffle),
            };
            sessionSettings = previous;
            reportedAutoplay = previous.autoplay;
            ownAutoplayItem = null;
            adoptedItems = new WeakSet();
            const current = currentItem();
            if (current) adoptedItems.add(current);
            // A session has no repeat or shuffle; autoplay is only read.
            turnOffRepeatAndShuffle();
            return previous;
        });
    }

    function restoreAfterSession(previous) {
        sessionSettings = null;
        if (!previous || typeof previous !== "object") return Promise.resolve();
        return asRemoteChange(async () => {
            const repeat = Number(previous.repeatMode) || REPEAT_OFF;
            if (Number(player.repeat) !== repeat) setRepeat(repeat);
            if (Boolean(previous.shuffle) !== Boolean(player.shuffle)) setShuffle(Boolean(previous.shuffle));
        });
    }

    /** Switch Deezer's autoplay as its settings page does. */
    async function setAutoplay(enabled) {
        const settings = { global: { has_up_next: enabled === true } };
        if (autoplayOn() === settings.global.has_up_next) return;
        store.dispatch({ type: "user/UPDATED_SETTINGS", data: { updatedSettings: settings, notify: false } });
        await call("user.setSettings", { settings });
    }

    /**
     * What Deezer would play after `entry`'s song, each with Deezer's own ID.
     * Empty when it can't tell.
     */
    async function recommend(entry) {
        try {
            const id = await resolveTrack(entry.track);
            const seed = (await loadSongs([id])).get(id);
            const body = await call("radio.getUpNext", { sng_id: id, art_id: seed?.ART_ID, limit: STATION_SONGS });
            return (Array.isArray(body?.data) ? body.data : [])
                .filter(data => playable(data) && songId(data) !== id)
                .map(data => withSource(descriptorOf(data), data));
        } catch {
            return [];
        }
    }

    // ---------------------------------------------------------------------
    // Interruptions (advertisements)
    // ---------------------------------------------------------------------

    let interrupted = false;
    let adAskedSince = null;
    let adActiveSince = null;

    /** An advertisement plays, or Deezer holds the song while it asks for one. */
    function adActive() {
        if (inAd()) return true;
        if (!player.eventAudio) {
            adAskedSince = null;
            return false;
        }
        adAskedSince ??= Date.now();
        return Date.now() - adAskedSince < AD_ANSWER_TIMEOUT_MS;
    }

    /** Whether an advertisement is really running, not only being asked for. */
    function adBreakRuns() {
        if (!adActive()) {
            adActiveSince = null;
            return false;
        }
        adActiveSince ??= Date.now();
        return interrupted || Date.now() - adActiveSince >= AD_GRACE_MS;
    }

    /**
     * Advertisements interrupt playback on free accounts: the runtime steps
     * out, and rejoins afterwards. What the user did to the queue until it is
     * over is still shared, before the rejoin puts the session's queue back.
     */
    function noteInterruption() {
        const active = adBreakRuns();
        if (active || interrupted) shareQueueChanges();
        if (active === interrupted) return active;
        interrupted = active;
        sessionPlay = null; // the advertisement's doing from here on
        sendEvent("Interruption", { active, reason: "ad" });
        if (!active) rebase();
        return active;
    }

    // ---------------------------------------------------------------------
    // Local state observation and operation emission
    // ---------------------------------------------------------------------

    let baseline = null;
    let baselineSettled = false;
    let userSeeked = false;
    let eventTimer = null;
    let emitWaitingSince = null;
    let pollTimer = null;
    let loadingSince = null;
    let unsubscribe = null;
    let ownAutoplayItem = null;

    function rebase() {
        try {
            baseline = getState();
            baselineSettled = !trackLoading();
            keepSessionPlay();
        } catch {
            baseline = null;
            baselineSettled = false;
        }
        userSeeked = false;
    }

    const ids = queue => queue.map(entry => entry.entryId);
    const sameIds = (left, right) => left.length === right.length && left.every((id, index) => id === right[index]);

    function queueEditOperations(before, after) {
        const beforeIds = ids(before);
        const afterIds = ids(after);
        if (sameIds(beforeIds, afterIds)) return [];

        const added = after.filter(entry => !beforeIds.includes(entry.entryId));
        const removed = beforeIds.filter(id => !afterIds.includes(id));

        if (removed.length === 0 && added.length > 0 && added.length <= 20 &&
            sameIds(beforeIds, afterIds.filter(id => beforeIds.includes(id)))) {
            return added.map(entry => ({ type: "queue.insert", entry, index: afterIds.indexOf(entry.entryId) }));
        }
        if (added.length === 0 && removed.length > 0 && removed.length <= 20 &&
            sameIds(afterIds, beforeIds.filter(id => afterIds.includes(id)))) {
            return removed.map(entryId => ({ type: "queue.remove", entryId }));
        }
        if (added.length === 0 && removed.length === 0) {
            const first = beforeIds.findIndex((id, index) => id !== afterIds[index]);
            for (const moved of [beforeIds[first], afterIds[first]]) {
                if (sameIds(beforeIds.filter(id => id !== moved), afterIds.filter(id => id !== moved))) {
                    return [{ type: "queue.move", entryId: moved, toIndex: afterIds.indexOf(moved) }];
                }
            }
        }
        return null;
    }

    function positionWasSought(before, after) {
        if (before.currentEntryId !== after.currentEntryId) return false;
        if (before.playback.isPlaying !== after.playback.isPlaying) return false;
        const actual = after.playback.positionMs - before.playback.positionMs;
        const elapsed = after.playback.positionCapturedAtMs - before.playback.positionCapturedAtMs;
        const expected = before.playback.isPlaying ? Math.max(0, elapsed) : 0;
        return Math.abs(actual - expected) > SEEK_THRESHOLD_MS;
    }

    /**
     * The operations that turn `before`'s queue and current song into
     * `after`'s; empty when they are the same.
     */
    function queueOperations(before, after) {
        if (before.currentEntryId === after.currentEntryId && sameIds(ids(before.queue), ids(after.queue))) return [];
        const currentChanged = before.currentEntryId !== after.currentEntryId;
        if (currentChanged && after.currentEntryId && before.queue[1]?.entryId === after.currentEntryId) {
            const edits = queueEditOperations(before.queue.slice(1), after.queue);
            if (edits) {
                return [{
                    type: "playback.advance",
                    targetEntryId: after.currentEntryId,
                    positionMs: after.playback.positionMs,
                    isPlaying: after.playback.isPlaying,
                }, ...edits];
            }
        } else if (!currentChanged) {
            const edits = queueEditOperations(before.queue, after.queue);
            if (edits) return edits;
        }
        return [{
            type: "queue.replace",
            entries: after.queue,
            currentEntryId: after.currentEntryId,
        }];
    }

    /**
     * Around an advertisement: share queue changes, but not playback, except
     * for the press on play that it comes before.
     */
    function shareQueueChanges() {
        if (applying > 0 || Date.now() < suppressLocalChangesUntil) {
            rebase();
            return;
        }
        const queue = readQueue();
        if (!queue.length) return;
        const before = baseline;
        baseline = stateFromQueue(queue);
        baselineSettled = false;
        userSeeked = false;
        if (!before) return;
        queueOperations(before, baseline).forEach(sendOperation);
        if (!interrupted && !before.playback.isPlaying && baseline.playback.isPlaying) {
            sendOperation({ type: "playback.setPlaying", isPlaying: true });
        }
    }

    function emitLocalChanges() {
        if (noteInterruption()) return;
        const suppressed = applying > 0 || Date.now() < suppressLocalChangesUntil;
        if (sessionSettings) keepSessionSettings({ fromUser: !suppressed });
        if (suppressed) {
            rebase();
            return;
        }
        sessionPlay = null;

        // Whether the song starts now or after an advertisement isn't known
        // yet; shared now, everyone else would start ahead of this client.
        if (adActive()) {
            scheduleEmit();
            return;
        }

        // Deezer's own autoplay took over after the session's last song: not
        // the session's. Pause it once, report nothing, and let the runtime
        // put the session's song back.
        if (sessionSettings) {
            const current = currentItem();
            if (current && isAutoplayItem(current)) {
                if (ownAutoplayItem !== current) {
                    ownAutoplayItem = current;
                    asRemoteChange(() => setPlaying(false)).catch(() => {});
                    sendEvent("OwnAutoplay");
                }
                rebase();
                return;
            }
        }

        const loading = trackLoading();
        if (loading && Date.now() - (loadingSince ??= Date.now()) < CHANGE_TIMEOUT_MS) {
            scheduleEmit();
            return;
        }
        loadingSince = null;

        const before = baseline;
        const beforeSettled = baselineSettled;
        const after = getState();
        baseline = after;
        baselineSettled = !loading;
        if (!before) return;

        const currentChanged = before.currentEntryId !== after.currentEntryId;
        const playingChanged = before.playback.isPlaying !== after.playback.isPlaying;
        queueOperations(before, after).forEach(sendOperation);
        if (playingChanged) {
            sendOperation({ type: "playback.setPlaying", isPlaying: after.playback.isPlaying });
        }

        let sought = false;
        if (!loading) {
            sought = beforeSettled
                ? positionWasSought(before, after)
                : userSeeked && !currentChanged;
            userSeeked = false;
        }
        if (sought) {
            sendOperation({ type: "playback.seek", entryId: after.currentEntryId, positionMs: after.playback.positionMs });
        }
        if (currentChanged || sought || playingChanged) sendEvent("PlaystateChange", getPlayState());
    }

    function runEmit() {
        try {
            emitLocalChanges();
        } catch (error) {
            sendEvent("Error", `Could not follow Deezer's state: ${error.message}`);
        }
    }

    function scheduleEmit() {
        clearTimeout(eventTimer);
        const emit = () => {
            eventTimer = null;
            emitWaitingSince = null;
            runEmit();
        };
        emitWaitingSince ??= Date.now();
        const left = EVENT_MAX_WAIT_MS - (Date.now() - emitWaitingSince);
        eventTimer = setTimeout(emit, Math.max(0, Math.min(EVENT_DEBOUNCE_MS, left)));
    }

    function subscribe() {
        const current = currentItem();
        if (current && (isPlaying() || player.isPaused())) {
            loadedId = songId(current.data);
            onDuration(null, player.getDuration());
        }
        const stopListening = listen(ownListeners);
        rebase();
        const stopWatching = watchPlayer(scheduleEmit, { position: false });
        unsubscribe = () => {
            stopListening();
            stopWatching();
        };
        pollTimer = setInterval(() => {
            if (!eventTimer) runEmit();
        }, POSITION_POLL_MS);
    }

    // ---------------------------------------------------------------------
    // Legacy methods retained for the current Rust/UI call sites
    // ---------------------------------------------------------------------

    function getPlayState() {
        const { queue: [current], playback } = getState();
        return {
            track: current ? { ...current.track, cover_url: current.track.coverUrl } : null,
            position_ms: playback.positionMs,
            timestamp_ms: Date.now(),
            playing: playback.isPlaying,
        };
    }

    // ---------------------------------------------------------------------
    // Lifecycle and public bridge API
    // ---------------------------------------------------------------------

    const recentEvents = [];

    function sendEvent(type, data) {
        const event = { type };
        if (data !== undefined) event.data = data;
        recentEvents.push({ at: Date.now(), ...event });
        if (recentEvents.length > RECENT_EVENT_LIMIT) recentEvents.shift();

        if (typeof window[EVENT_BINDING] !== "function") {
            console.warn("[Attune] CDP event binding is unavailable", type);
            return;
        }
        window[EVENT_BINDING](JSON.stringify(event));
    }

    function sendOperation(operation) {
        sendEvent("Operation", operation);
    }

    let disposed = false;

    async function initialise() {
        await waitForApp();
        // Replaced by a newer copy of this script while starting: going on
        // would have both share every change, under different IDs.
        if (disposed) return;
        subscribe();
        await asRemoteChange(restoreQueue).catch(error => {
            console.warn("[Attune] Deezer's queue could not be put back", error);
        });
        if (disposed) return;
        bridge.ready = true;
        sendEvent("Ready");
        console.info("[Attune] Deezer adapter ready");
    }

    async function dispose() {
        disposed = true;
        clearTimeout(eventTimer);
        clearInterval(pollTimer);
        eventTimer = null;
        pollTimer = null;
        unsubscribe?.();
        unsubscribe = null;
        baseline = null;
        sessionSettings = null;
        ownAutoplayItem = null;
        resolvedIdCache.clear();
        songCache.clear();
        bridge.ready = false;

        if (window[BRIDGE_KEY] === bridge) delete window[BRIDGE_KEY];
        if (window.bridge === bridge) delete window.bridge;
    }

    async function songFor(track) {
        const id = await resolveTrack(track);
        const data = (await loadSongs([id])).get(id);
        if (!playable(data)) throw new TrackLookupError(`Deezer could not load "${track.title}"`);
        return { entryId: crypto.randomUUID(), id, data };
    }

    const bridge = {
        version: BRIDGE_VERSION,
        ready: false,
        initialise,
        dispose,
        sendEvent,
        recentEvents,
        getState,
        getSnapshot: getState,
        applySnapshot,
        applyOperation,
        prefetch,
        settle,
        prepareForSession,
        restoreAfterSession,
        // For a session that starts meanwhile: events only tell of changes.
        interruption: () => (interrupted ? { active: true, reason: "ad" } : null),
        recommend,
        setAutoplay,

        // Existing controller commands.
        getPlayState,
        playTrack: track => asRemoteChange(async () => {
            const song = await songFor(track);
            await replaceAndStart(song.data, song.entryId, null, Date.now());
        }),
        pause: () => asRemoteChange(() => setPlaying(false)),
        resume: () => asRemoteChange(() => setPlaying(true)),
        seek: targetMs => asRemoteChange(() => seek(targetMs)),
        next: () => {
            const next = getState().queue[1];
            if (!next) return Promise.resolve();
            return applyOperation({ type: "playback.advance", targetEntryId: next.entryId, positionMs: 0, isPlaying: true });
        },
        previous: () => asRemoteChange(() => seek(0)),
        addToQueue: tracks => asRemoteChange(async () => {
            if (!readQueue().length) throw new Error("Nothing is playing in Deezer");
            const songs = await Promise.all(tracks.map(songFor));
            writeUpcoming([...readQueue().slice(1).map(asWanted), ...songs]);
        }),
        moveQueueItem: (fromIndex, toIndex) => {
            const entry = getState().queue[fromIndex];
            if (!entry) throw new RangeError("Queue index is out of range");
            return applyOperation({ type: "queue.move", entryId: entry.entryId, toIndex });
        },
        removeFromQueue: index => {
            const entry = getState().queue[index];
            if (!entry) throw new RangeError("Queue index is out of range");
            return applyOperation({ type: "queue.remove", entryId: entry.entryId });
        },
    };

    window[BRIDGE_KEY] = bridge;
    window.bridge = bridge;

    try {
        await initialise();
    } catch (error) {
        if (!disposed) {
            console.error("[Attune] Deezer adapter initialization failed", error);
            sendEvent("Error", error?.message ?? String(error));
        }
    }

    return bridge;
})();

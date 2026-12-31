/*
 * Attune adapter for SoundCloud (soundcloud.com in a Chromium browser).
 *
 * This script runs inside the page. All SoundCloud implementation details
 * stay here; Rust only talks to the shared bridge contract.
 *
 * SoundCloud's web app is a webpack 4 bundle whose module numbers change
 * between releases, so every internal is found at runtime by the methods it
 * exposes, never by a hard-coded module id (as the TIDAL adapter finds its
 * Redux store). The internals used (all verified live, 2026-12-23, against
 * `__sc_version` 1797597402):
 *   - the play manager singleton (`replaceQueue`, `setCurrentItem`,
 *     `getQueue`, `getCurrentSound`, `getQueueState`, `playCurrent`, …),
 *   - the track Sound model constructor (`new Sound(data, { parse: true })`),
 *   - the API client (`callEndpoint(name, pathParams, query)`),
 *   - the ad controller (`isAdBreakActive`),
 *   - the repeat-mode enum (`{ none, one, all }`).
 * Each is validated before use; a missing one fails startup with a clear
 * "this SoundCloud version isn't supported yet" error.
 */
(async () => {
    "use strict";

    // Advertisements and embeds run in frames of the page, which get this
    // script too. The player is only in the top frame; elsewhere the adapter
    // would wait for it and report a failure (seen live).
    if (window.top !== window) return null;

    const BRIDGE_KEY = "__ATTUNE_BRIDGE_V1__";
    const BRIDGE_VERSION = 1;
    const EVENT_BINDING = "__jamEvent";
    const APP_TIMEOUT_MS = 30_000;
    const SEARCH_TIMEOUT_MS = 12_000;
    const SEARCH_CONCURRENCY = 4;
    const SEARCH_LIMIT = 20;
    // Several store events fire for one action; handle the last.
    const EVENT_DEBOUNCE_MS = 150;
    // ... but not for longer than this while they keep coming.
    const EVENT_MAX_WAIT_MS = 1_000;
    // Seeks and plays don't always come with an event we listen to; poll.
    const POSITION_POLL_MS = 500;
    const REMOTE_CHANGE_SUPPRESSION_MS = 300;
    const CHANGE_TIMEOUT_MS = 5_000;
    const TRACK_START_TIMEOUT_MS = 15_000;
    const TRACK_HOLD_STABLE_MS = 500;
    const TRACK_HOLD_RETRY_MS = 250;
    // Waits react to store and sound events; this is a safety net only. While
    // a Chromium page is hidden and silent its timers run once a second
    // (verified live in TIDAL and YouTube Music), which is exactly while a
    // song is held paused, so nothing relies on a short timer alone.
    const FALLBACK_CHECK_MS = 250;
    const POSITION_TOLERANCE_MS = 1_000;
    // Before a song SoundCloud asks whether there is an advertisement, which
    // looks like one for a second or two (seen live). Only longer is one.
    const AD_GRACE_MS = 2_500;
    // What is left once a song plays is corrected if it is more than this.
    const FINE_TOLERANCE_MS = 300;
    const FINE_SETTLE_MS = 250;
    const FINE_TRIES = 3;
    const MAX_SEEK_LEAD_MS = 2_000;
    // A paused song stays this far before its end: a seek to the very end
    // counts as the song finishing, and SoundCloud's autoplay takes over.
    // The session's last song ends there, so putting it back started autoplay
    // again, once a second (seen live).
    const PAUSED_END_MARGIN_MS = 1_000;
    // A position jump larger than this is a seek, not playback drift.
    const SEEK_THRESHOLD_MS = 1_500;
    const SETTLE_TIMEOUT_MS = 8_000;
    const SETTLE_STABLE_MS = 1_000;
    const SETTLE_PAUSED_MS = 1_500;
    const RECENT_EVENT_LIMIT = 200;
    const STATION_SONGS = 10;
    const DETAILS_BATCH = 50;
    // Songs of a list the user starts that are shared at once.
    const LIST_SONGS = 80;
    const LIST_TIMEOUT_MS = 1_500;
    // The Sound events that mean "playback changed" (not "time", which fires
    // several times a second and would never let a debounce settle).
    const SOUND_EVENTS = ["play", "pause", "seeked", "finish", "playStart", "buffering:start", "buffering:end"];

    const existingBridge = window[BRIDGE_KEY];
    if (existingBridge?.version === BRIDGE_VERSION && existingBridge.ready) {
        existingBridge.sendEvent("Ready");
        return existingBridge;
    }
    if (typeof existingBridge?.dispose === "function") {
        await existingBridge.dispose();
    }

    const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

    // ---------------------------------------------------------------------
    // App discovery
    // ---------------------------------------------------------------------

    // Everything discovered from the bundle, filled by `waitForApp`.
    let player = null; // the play manager singleton
    let SoundModel = null; // the track Sound constructor
    let api = null; // the API client
    let ads = null; // the ad controller (optional)
    let REPEAT = { none: "none", one: "one", all: "all" };

    /** Hand ourselves webpack's `require`, via the chunk-loading array. */
    function webpackRequire() {
        if (window.__ATTUNE_SC_REQUIRE) return window.__ATTUNE_SC_REQUIRE;
        const jsonp = window.webpackJsonp;
        if (!Array.isArray(jsonp) || typeof jsonp.push !== "function") return null;
        const id = `__attune_${Math.random().toString(36).slice(2)}`;
        let required = null;
        try {
            jsonp.push([[id], { [id]: (module, exports, require) => { required = require; } }, [[id]]]);
        } catch {
            return null;
        }
        if (required && required.c) window.__ATTUNE_SC_REQUIRE = required;
        return window.__ATTUNE_SC_REQUIRE ?? null;
    }

    const isFn = value => typeof value === "function";

    // Find a cached module whose exports satisfy `test`. Modules are only in
    // the cache once the app has executed them, so this is retried until the
    // app has booted.
    function findExport(require, test) {
        for (const key of Object.keys(require.c)) {
            let exports;
            try {
                exports = require.c[key]?.exports;
            } catch {
                continue;
            }
            if (exports == null) continue;
            try {
                if (test(exports)) return exports;
            } catch {
                // A getter on the exports threw; not the one we want.
            }
        }
        return null;
    }

    function discover() {
        const require = webpackRequire();
        if (!require || !require.c) return false;

        player ??= findExport(require, exports =>
            isFn(exports.replaceQueue) &&
            isFn(exports.setCurrentItem) &&
            isFn(exports.getQueue) &&
            isFn(exports.getQueueState) &&
            isFn(exports.getCurrentSound) &&
            isFn(exports.playCurrent) &&
            isFn(exports.enableAutoplay));
        SoundModel ??= findExport(require, exports =>
            isFn(exports) &&
            exports.prototype?.resource_type === "sound" &&
            isFn(exports.prototype.seek) &&
            isFn(exports.prototype.createPlayer) &&
            isFn(exports.prototype.isPlayable));
        api ??= findExport(require, exports => isFn(exports.callEndpoint) && isFn(exports.callEndpointByUrl));
        ads ??= findExport(require, exports => isFn(exports.isAdBreakActive) && isFn(exports.getCurrentAdSound));
        const repeat = findExport(require, exports =>
            exports && typeof exports === "object" &&
            "none" in exports && "one" in exports && "all" in exports && !isFn(exports.none));
        if (repeat) REPEAT = repeat;

        return Boolean(player && SoundModel && api);
    }

    async function waitForApp() {
        const deadline = performance.now() + APP_TIMEOUT_MS;
        while (performance.now() < deadline) {
            if (discover()) return;
            await sleep(150);
        }
        throw new Error("Timed out waiting for SoundCloud's player; this version may not be supported yet");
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
            "Track unavailable on SoundCloud: " + failures.map(failure => failure.error.message).join("; "),
        );
        error.code = "trackUnavailable";
        error.details = { entryIds: failures.map(failure => failure.entry.entryId) };
        return error;
    }

    /** Call an endpoint and resolve to its body (SoundCloud wraps it in `{ body }`). */
    function callBody(name, pathParams = {}, query = {}) {
        return Promise.resolve(api.callEndpoint(name, pathParams, query)).then(
            response => response?.body ?? response,
            error => {
                const status = error?.status ?? error?.statusCode;
                throw new TrackLookupError(`SoundCloud request "${name}" failed${status ? ` (status ${status})` : ""}`);
            },
        );
    }

    function withTimeout(promise, message) {
        let timer = null;
        const timeout = new Promise((_, reject) => {
            timer = setTimeout(() => reject(new TrackLookupError(message)), SEARCH_TIMEOUT_MS);
        });
        return Promise.race([Promise.resolve(promise), timeout]).finally(() => clearTimeout(timer));
    }

    // Whether this account can play Go+ ("SNIP") tracks in full. Free
    // accounts get a 30-second preview, which can't be played in step, so a
    // SNIP track is treated as unavailable there. Read once at start-up.
    let canPlayGoPlus = false;

    async function readSubscription() {
        try {
            const me = await callBody("me", {}, {});
            const product = me?.consumer_subscription?.product?.id ?? me?.product?.id;
            canPlayGoPlus = Boolean(product) && product !== "free";
        } catch {
            canPlayGoPlus = false;
        }
    }

    // ---------------------------------------------------------------------
    // Track metadata and matching
    // ---------------------------------------------------------------------

    const matcher = globalThis.__ATTUNE_MATCHER__;

    // Read a field from a raw track object or a Sound model (which uses `.get`).
    const field = (source, key) => (isFn(source?.get) ? source.get(key) : source?.[key]);

    function finiteOrNull(value) {
        const number = Number(value);
        return value != null && Number.isFinite(number) ? Math.round(number) : null;
    }

    // Artwork is ".../artworks-xxxxx-large.jpg"; ask for a larger square.
    function coverUrlOf(url) {
        if (typeof url !== "string" || !url.startsWith("https://")) return null;
        const upgraded = url.replace(/-large\.(jpg|png)(\?.*)?$/i, "-t500x500.$1");
        return upgraded.length <= 1024 ? upgraded : null;
    }

    // People type these in themselves, and the session refuses a whole queue
    // over one control character or overlong text.
    const cleanText = value => Array.from(String(value ?? "").replace(/\p{Cc}+/gu, " ").trim()).slice(0, 120).join("");

    function cleanIsrc(value) {
        const isrc = String(value ?? "").trim();
        return /^[a-z0-9-]{1,32}$/i.test(isrc) ? isrc : null;
    }

    function userName(source) {
        const user = field(source, "user");
        if (!user) return null;
        return cleanText(isFn(user.get) ? user.get("username") : user.username) || null;
    }

    /**
     * A track descriptor from a raw track object or a queue item's Sound.
     * SoundCloud credits the artist(s) in `publisher_metadata.artist`, a
     * comma-separated string filled in by the distributor; the uploader's
     * name is added so an official upload ("Daft Punk") still matches.
     */
    function descriptorOf(source) {
        const pm = field(source, "publisher_metadata") ?? {};
        const credited = String(pm.artist ?? "").split(/\s*,\s*/).map(cleanText).filter(Boolean);
        const uploader = userName(source);
        const artists = [...new Set([...credited.slice(0, 20), uploader].filter(Boolean))];
        return {
            title: cleanText(field(source, "title")),
            artists,
            isrc: cleanIsrc(pm.isrc),
            album: cleanText(pm.album_title) || null,
            // `full_duration` is the whole song; `duration` is 30 s for a preview.
            durationMs: finiteOrNull(field(source, "full_duration") ?? field(source, "duration")),
            coverUrl: coverUrlOf(field(source, "artwork_url")),
        };
    }

    /**
     * The SoundCloud track ID with the descriptor, so other SoundCloud
     * listeners play this exact track without a search.
     */
    function withSource(track, idSource) {
        const id = String(field(idSource, "id") ?? "");
        return /^\d+$/.test(id) ? { ...track, provider: "SoundCloud", providerTrackId: id } : track;
    }

    /**
     * Whether a track can be played in step with a session. A "SNIP" track
     * is a Go+ preview (30 s) unless this account is a subscriber; "BLOCK"
     * is geo-blocked; anything not streamable is out.
     */
    function playable(track) {
        if (!track || track.kind !== "track" || track.streamable === false) return false;
        if (track.policy === "BLOCK") return false;
        if (track.policy === "SNIP" && !canPlayGoPlus) return false;
        return true;
    }

    const resolvedIdCache = new Map();

    async function searchTracks(term) {
        const body = await withTimeout(
            callBody("searchCategory", { category: "tracks" }, { q: term, limit: SEARCH_LIMIT }),
            `SoundCloud search timed out for "${term}"`,
        );
        return (body?.collection ?? []).filter(playable);
    }

    const asCandidate = data => ({ data, track: descriptorOf(data) });

    /**
     * The SoundCloud track ID for a descriptor. ISRC search returns nothing
     * on SoundCloud (verified live), so only text search is used.
     */
    async function resolveTrack(track) {
        const known = matcher.knownId(track, "SoundCloud");
        if (known) return known;

        const key = matcher.cacheKey(track);
        if (resolvedIdCache.has(key)) return resolvedIdCache.get(key);

        const found = await matcher.searchText(
            track,
            async term => (await searchTracks(term)).map(asCandidate),
            { idOf: candidate => String(candidate.data.id) },
        );
        if (!found) throw new TrackLookupError(`No matching SoundCloud track found for "${track.title}"`);
        const id = String(found.data.id);
        resolvedIdCache.set(key, id);
        return id;
    }

    // Resolve entries independently, a few at a time. Entries already in the
    // queue (`known`: entryId -> track ID) need no lookup.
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
     * Load Sound models for track IDs. An ID SoundCloud doesn't return is
     * left out of the map. Loaded Sounds are kept so the same track isn't
     * fetched twice. SoundCloud refuses more than `DETAILS_BATCH` at once
     * (status 400, seen live: a long queue never loaded, and each resync
     * asked for the same). Batches that load count even if another fails.
     */
    const soundCache = new Map();

    async function loadSounds(ids) {
        const found = new Map();
        const missing = [];
        for (const id of ids) {
            if (soundCache.has(id)) found.set(id, soundCache.get(id));
            else if (!missing.includes(id)) missing.push(id);
        }
        if (missing.length) {
            const batches = [];
            for (let start = 0; start < missing.length; start += DETAILS_BATCH) {
                batches.push(withTimeout(
                    callBody("trackBatch", {}, { ids: missing.slice(start, start + DETAILS_BATCH).join(",") }),
                    "SoundCloud took too long to load tracks",
                ));
            }
            const results = await Promise.allSettled(batches);
            const failed = results.find(result => result.status === "rejected");
            if (failed && !found.size && results.every(result => result.status === "rejected")) throw failed.reason;
            if (failed) console.warn("[Attune]", failed.reason.message);
            const byId = new Map(results
                .flatMap(({ value: body }) => (Array.isArray(body) ? body : body?.collection ?? []))
                .map(data => [String(data.id), data]));
            for (const id of missing) {
                const data = byId.get(id);
                if (!data) continue;
                const sound = new SoundModel(data, { parse: true });
                soundCache.set(id, sound);
                found.set(id, sound);
            }
        }
        return found;
    }

    // Only the first few songs of a playlist come with their details; the
    // others are an ID until SoundCloud needs them (verified live). They are
    // asked for here, as the session refuses a queue with a nameless song.
    const detailsById = new Map(); // track ID -> its data, or null: not there
    let detailsRequest = null;

    const hasDetails = sound => Boolean(cleanText(field(sound, "title")));
    const detailsOf = sound => (hasDetails(sound) ? sound : detailsById.get(String(sound.id)) ?? null);
    const lacksDetails = sound => !hasDetails(sound) && !detailsById.has(String(sound.id));

    /** Ask for details still missing in `queue`; the request while it runs, else null. */
    function requestDetails(queue) {
        if (detailsRequest) return detailsRequest;
        const wanted = [...new Set(queue.filter(entry => lacksDetails(entry.sound)).map(entry => entry.id))]
            .slice(0, DETAILS_BATCH);
        if (!wanted.length) return null;
        detailsRequest = withTimeout(
            callBody("trackBatch", {}, { ids: wanted.join(",") }),
            "SoundCloud took too long to load tracks",
        ).then(
            body => {
                const list = Array.isArray(body) ? body : body?.collection ?? [];
                const byId = new Map(list.map(data => [String(data.id), data]));
                for (const id of wanted) detailsById.set(id, byId.get(id) ?? null);
            },
            error => {
                // Left out rather than asked for again and again.
                console.warn("[Attune]", error.message);
                for (const id of wanted) detailsById.set(id, null);
            },
        ).finally(() => {
            detailsRequest = null;
            if (unsubscribe) scheduleEmit();
        });
        return detailsRequest;
    }

    // ---------------------------------------------------------------------
    // Queue items
    // ---------------------------------------------------------------------
    //
    // Verified live: the play manager's queue is a Backbone collection that
    // includes already-played items (history) before `currentIndex`. Each
    // item is an object with a `.sound`; the same song twice is two items
    // sharing one Sound. `replaceQueue` reuses the item objects passed in,
    // and `queue.add`/`queue.remove` keep the others, so an entry ID is kept
    // per item object.
    //
    // `explicit` only means "added with Add to Next up" (and by Attune): songs
    // the user starts from the page aren't, and neither are those of the app's
    // own autoplay ("fallback"). Autoplay's come from its recommender, without
    // the page layout a click leaves (both verified live).

    const entryIdByItem = new WeakMap();
    const sessionItems = new WeakSet(); // made here, for the session's entries
    let idleItem = null; // see `unload`

    function entryIdOf(item) {
        if (!entryIdByItem.has(item)) entryIdByItem.set(item, crypto.randomUUID());
        return entryIdByItem.get(item);
    }

    // Autoplay songs that were already current when the session started: what
    // the user was listening to, so theirs to share.
    let adoptedItems = new WeakSet();

    const isAutoplayItem = item =>
        item != null &&
        item.explicit !== true &&
        item.sourceInfo?.type === "recommender" &&
        !item.contextSnapshot?.layoutInfo &&
        !adoptedItems.has(item);

    const queueOf = () => player.getQueue();
    const currentIndexOf = () => {
        const index = player.getQueueState()?.currentIndex;
        return Number.isInteger(index) ? index : -1;
    };
    const currentItem = () => {
        const index = currentIndexOf();
        return index >= 0 ? queueOf().at(index) : null;
    };
    const currentSound = () => player.getCurrentSound() ?? null;

    /** Build a queue item for a Sound, tagged with its session entry ID. */
    function makeItem(sound, entryId) {
        const item = player.createExplicitQueueItem(sound, sound, null);
        entryIdByItem.set(item, entryId);
        sessionItems.add(item);
        return item;
    }

    /** The session queue (current item first): `[{ item, sound, id, index }]`. */
    function readQueue() {
        const queue = queueOf();
        const start = currentIndexOf();
        const result = [];
        if (start < 0) return result;
        if (idleItem) {
            // Left over from an emptied session, until the user plays it.
            if (queue.at(start) === idleItem && !soundPlaying(idleItem.sound)) return result;
            idleItem = null;
        }
        const length = queue.length;
        for (let index = start; index < length; index += 1) {
            const item = queue.at(index);
            // Autoplay songs sit after the session's queue; stop at the first.
            if (isAutoplayItem(item)) break;
            const sound = item?.sound;
            if (!sound || sound.id == null) continue;
            // SoundCloud has no details for it: removed or private.
            if (!hasDetails(sound) && detailsById.get(String(sound.id)) === null) continue;
            result.push({ item, sound, id: String(sound.id), index });
        }
        return result;
    }

    // ---------------------------------------------------------------------
    // Player state
    // ---------------------------------------------------------------------

    const soundPlaying = sound => Boolean(sound && isFn(sound.isPlaying) && sound.isPlaying());
    const soundBuffering = sound => Boolean(sound && isFn(sound.isBuffering) && sound.isBuffering());
    const soundPositionMs = sound => {
        if (!sound || !isFn(sound.currentTime)) return 0;
        const value = Number(sound.currentTime());
        return Number.isFinite(value) ? Math.max(0, Math.round(value)) : 0;
    };
    // A Sound has a player once it is (pre)loaded; `replaceQueue({pause})`
    // preloads, so the current sound is ready without playing.
    const soundReady = sound => Boolean(sound && sound.player);

    function stateFromQueue(queue) {
        if (!queue.length) {
            return {
                queue: [],
                currentEntryId: null,
                playback: { isPlaying: false, positionMs: 0, positionCapturedAtMs: Date.now() },
            };
        }
        // Songs whose details are still coming follow once they are there.
        const entries = queue.filter(entry => detailsOf(entry.sound)).map(entry => ({
            entryId: entryIdOf(entry.item),
            track: withSource(descriptorOf(detailsOf(entry.sound)), entry.sound),
        }));
        const current = currentItem();
        const loaded = current === queue[0].item && soundReady(queue[0].sound);
        return {
            queue: entries,
            currentEntryId: detailsOf(queue[0].sound) ? entries[0].entryId : null,
            playback: {
                // An advertisement holds the song it plays before; that isn't
                // the user pausing it.
                isPlaying: adActive() || (loaded && soundPlaying(queue[0].sound)),
                positionMs: loaded ? soundPositionMs(queue[0].sound) : 0,
                positionCapturedAtMs: Date.now(),
            },
        };
    }

    function getState() {
        return stateFromQueue(readQueue());
    }

    function trackLoading(queue = readQueue()) {
        if (!queue.length) return false;
        const current = currentItem();
        if (current !== queue[0].item) return true;
        return soundBuffering(queue[0].sound);
    }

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
                setTimeout(() => noteInterruption(), 0);
            }
        });
        applyChain = run.catch(() => {});
        return run;
    }

    /**
     * Call `check` (in a microtask) whenever the player may have changed:
     * play-manager events, queue events, and the current Sound's own events,
     * re-bound whenever the current sound changes. Plus a fallback timer,
     * because a hidden, silent page throttles its timers to once a second
     * exactly while a song is held — events still arrive on time.
     */
    function watchPlayer(check) {
        let scheduled = false;
        let stopped = false;
        let boundSound = null;
        let fallback = null;
        const run = () => {
            scheduled = false;
            if (!stopped) check();
        };
        const schedule = () => {
            if (scheduled || stopped) return;
            scheduled = true;
            Promise.resolve().then(run);
            bindSound();
        };
        function bindSound() {
            const sound = currentSound();
            if (sound === boundSound) return;
            if (boundSound && isFn(boundSound.off)) {
                SOUND_EVENTS.forEach(type => boundSound.off(type, schedule));
            }
            boundSound = sound;
            if (sound && isFn(sound.on)) {
                SOUND_EVENTS.forEach(type => sound.on(type, schedule));
            }
        }
        player.on("all", schedule);
        const queue = queueOf();
        queue.on("all", schedule);
        bindSound();
        const poll = () => {
            schedule();
            fallback = setTimeout(poll, FALLBACK_CHECK_MS);
        };
        fallback = setTimeout(poll, FALLBACK_CHECK_MS);
        return () => {
            stopped = true;
            clearTimeout(fallback);
            player.off("all", schedule);
            queue.off("all", schedule);
            if (boundSound && isFn(boundSound.off)) SOUND_EVENTS.forEach(type => boundSound.off(type, schedule));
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

    /** `positionMs`, but not at the very end of a song that is paused. */
    function pausedPosition(sound, positionMs) {
        const duration = Number(sound?.getMediaDuration?.() || field(sound, "full_duration"));
        if (!(duration > PAUSED_END_MARGIN_MS)) return positionMs;
        return Math.min(positionMs, duration - PAUSED_END_MARGIN_MS);
    }

    async function setPlaying(isPlaying) {
        const want = Boolean(isPlaying);
        const sound = currentSound();
        if (!sound) {
            const queue = readQueue();
            if (want && queue.length) player.setCurrentItem(queue[0].item, { userInitiated: false });
            return;
        }
        if (soundPlaying(sound) === want && !soundBuffering(sound)) return;
        if (want) player.playCurrent({ userInitiated: false });
        else player.pauseCurrent();
        await waitFor(() => {
            const now = currentSound();
            return now && soundPlaying(now) === want && !soundBuffering(now);
        }, 2_000);
    }

    async function seek(positionMs) {
        if (!Number.isFinite(positionMs) || positionMs < 0) {
            throw new TypeError("positionMs must be a non-negative number");
        }
        const sound = currentSound();
        if (!sound) return;
        const item = currentItem();
        const calledAt = Date.now();
        const playing = soundPlaying(sound);
        if (!playing) positionMs = pausedPosition(sound, positionMs);
        sound.seek(positionMs + (playing ? seekLeadMs : 0));
        await waitFor(() => Math.abs(soundPositionMs(currentSound()) - positionMs) <= SEEK_THRESHOLD_MS, 2_000);
        if (playing) await lineUp(item, () => positionMs + Date.now() - calledAt, true);
    }

    // How far a seek in a playing song falls short, as last measured.
    let seekLeadMs = 0;

    /**
     * Line a playing song up with `target()`. It says it plays while its first
     * seconds still load, and then stays that far behind (1.4 s, seen live).
     * A seek itself also costs a second, nearly always while the page is in
     * the background (measured live), so aim ahead by what the last one fell
     * short, and look again. `sought`: it was already sent to the target.
     */
    async function lineUp(item, target, sought = false) {
        const sound = currentSound();
        const here = () => currentSound() === sound && currentItem() === item && soundPlaying(sound) && !adActive();
        for (let tries = 0; ; tries += 1) {
            const from = soundPositionMs(sound);
            await waitFor(() => !here() || soundPositionMs(sound) - from >= FINE_SETTLE_MS, 2_000);
            if (!here() || tries >= FINE_TRIES) return;
            const behind = target() - soundPositionMs(sound);
            if (Math.abs(behind) <= FINE_TOLERANCE_MS) return;
            if (sought || tries > 0) seekLeadMs = Math.max(0, Math.min(MAX_SEEK_LEAD_MS, seekLeadMs + behind));
            sound.seek(target() + seekLeadMs);
        }
    }

    /**
     * Bring the current item to the session's position and play state, and
     * hold it there until it stays put (a late auto-resume, a background
     * timer or a slow load can move it once).
     */
    async function holdPlayback(item, playback, calledAt, timeoutMs = CHANGE_TIMEOUT_MS) {
        if (!playback) return;
        const want = Boolean(playback.isPlaying);
        const target = () => (want
            ? Math.max(0, (playback.positionMs ?? 0) + Date.now() - calledAt)
            : pausedPosition(item.sound, Math.max(0, playback.positionMs ?? 0)));
        let sought = false;
        const held = await holdUntil({
            timeoutMs,
            stableMs: TRACK_HOLD_STABLE_MS,
            // Nothing moves during an advertisement; the runtime rejoins after.
            abort: adBreakRuns,
            matches: () => {
                const sound = currentSound();
                return currentItem() === item && soundReady(sound) && !soundBuffering(sound) &&
                    soundPlaying(sound) === want &&
                    Math.abs(soundPositionMs(sound) - target()) <= POSITION_TOLERANCE_MS;
            },
            correct: () => {
                const sound = currentSound();
                if (adActive() || currentItem() !== item || !soundReady(sound)) return false;
                if (Math.abs(soundPositionMs(sound) - target()) > POSITION_TOLERANCE_MS) {
                    sound.seek(target() + (want ? seekLeadMs : 0));
                    sought = soundPlaying(sound);
                }
                if (soundPlaying(sound) !== want) {
                    if (want) player.playCurrent({ userInitiated: false });
                    else player.pauseCurrent();
                }
                return true;
            },
        });
        if (held && want) await lineUp(item, target, sought);
    }

    /** Start an item that is already in the queue, held at `playback`. */
    async function startItem(item, playback, calledAt) {
        player.setCurrentItem(item, { pause: true, userInitiated: false });
        await waitFor(() => currentItem() === item || adBreakRuns(), TRACK_START_TIMEOUT_MS);
        await holdPlayback(item, playback ?? { isPlaying: true, positionMs: 0 }, calledAt, TRACK_START_TIMEOUT_MS);
    }

    /** Replace the whole queue with a single current item and start it. */
    async function replaceAndStart(sound, entryId, playback, calledAt) {
        const item = makeItem(sound, entryId);
        try {
            // `{ pause: true }` loads the song paused; the hold then seeks and,
            // if the session is playing, plays. So a paused join is silent.
            player.replaceQueue([item], 0, { pause: true });
            await waitFor(() => currentItem() === item || adBreakRuns(), TRACK_START_TIMEOUT_MS);
            await holdPlayback(item, playback ?? { isPlaying: true, positionMs: 0 }, calledAt, TRACK_START_TIMEOUT_MS);
        } catch (error) {
            if (error instanceof TrackLookupError) throw error;
            throw new Error(`SoundCloud could not start the current song: ${error?.message ?? error}`);
        }
    }

    /** Make `items` everything after the current item, keeping the current playing. */
    function writeUpcomingItems(items) {
        const queue = queueOf();
        const current = currentIndexOf();
        if (current < 0) return;
        // Remove everything after the current item (autoplay songs included),
        // last first so indices stay valid, then re-add in order. Removing and
        // adding after the current item doesn't touch it, so it plays on.
        for (let index = queue.length - 1; index > current; index -= 1) {
            queue.remove(queue.at(index));
        }
        if (items.length) queue.add(items, { at: current + 1 });
    }

    /**
     * Nothing left to play. SoundCloud's queue can't be emptied:
     * `replaceQueue([], -1)` throws while a song is loaded, and without a
     * current song the page can't start another one until it is reloaded
     * (both verified live). So the last song stays, paused, and doesn't count.
     */
    async function unload() {
        player.pauseCurrent();
        writeUpcomingItems([]);
        idleItem = currentItem();
    }

    function knownIds(queue = readQueue()) {
        const known = new Map();
        for (const entry of queue) known.set(entryIdOf(entry.item), entry.id);
        return known;
    }

    /**
     * Load `entries` (current first). Resolves to `{ unavailableEntryIds }`:
     * an upcoming entry without a playable match is left out and reported; if
     * the current entry has no match, nothing changes and a `trackUnavailable`
     * error is thrown. The current song is placed first and the rest looked
     * up meanwhile (lookups don't touch the queue).
     */
    async function loadQueue(entries, playback, calledAt = Date.now()) {
        if (!Array.isArray(entries)) throw new TypeError("Queue entries must be an array");
        if (entries.length === 0) {
            await unload();
            return { unavailableEntryIds: [] };
        }

        const known = knownIds();
        const [current] = await resolveEntries([entries[0]], known);
        if (current.error) throw trackUnavailableError([current]);
        const currentSoundModel = (await loadSounds([current.id])).get(current.id);
        if (!currentSoundModel || !currentSoundModel.isPlayable()) {
            throw trackUnavailableError([{ entry: current.entry, error: new TrackLookupError(`"${current.entry.track.title}" can't be played on SoundCloud`) }]);
        }

        const lookups = resolveEntries(entries.slice(1), known);
        lookups.catch(() => {});

        const existing = readQueue();
        const queued = existing.find(entry => entryIdOf(entry.item) === current.entry.entryId);
        if (existing.length && entryIdOf(existing[0].item) === current.entry.entryId) {
            // Already current: keep it, line up the playback if asked.
            if (playback) await holdPlayback(existing[0].item, playback, calledAt);
        } else if (queued) {
            await startItem(queued.item, playback ?? { isPlaying: true, positionMs: 0 }, calledAt);
        } else {
            await replaceAndStart(currentSoundModel, current.entry.entryId, playback, calledAt);
        }

        const rest = await lookups;
        const unavailable = rest.filter(result => result.error).map(result => result.entry.entryId);
        const okRest = rest.filter(result => !result.error);
        const sounds = await loadSounds(okRest.map(result => result.id));
        const wantedItems = [];
        for (const result of okRest) {
            const sound = sounds.get(result.id);
            if (sound && sound.isPlayable()) wantedItems.push(makeItem(sound, result.entry.entryId));
            else unavailable.push(result.entry.entryId);
        }

        // The song may have ended during the lookups; then the queue moved on
        // and the session's own advance follows, so don't rewrite it.
        const now = readQueue();
        if (now.length && entryIdOf(now[0].item) === current.entry.entryId) {
            writeUpcomingItems(wantedItems);
        }
        return { unavailableEntryIds: unavailable };
    }

    // ---------------------------------------------------------------------
    // Session operations
    // ---------------------------------------------------------------------

    function applySnapshot(nextState) {
        if (!nextState || !Array.isArray(nextState.queue) || !nextState.playback) {
            throw new TypeError("Invalid Attune music state");
        }
        const calledAt = Date.now();
        return asRemoteChange(() => {
            const entries = nextState.queue;
            const start = nextState.currentEntryId == null
                ? 0
                : entries.findIndex(entry => entry.entryId === nextState.currentEntryId);
            if (start < 0) throw new Error(`Current queue entry was not found: ${nextState.currentEntryId}`);
            return loadQueue(entries.slice(start), nextState.playback, calledAt);
        });
    }

    async function prefetch(entries) {
        if (!Array.isArray(entries)) throw new TypeError("Queue entries must be an array");
        const results = await resolveEntries(entries, knownIds());
        const resolved = results.filter(result => !result.error);
        // Cache the Sounds too, so loading them later is quick.
        await loadSounds(resolved.map(result => result.id)).catch(() => {});
        return { unavailableEntryIds: results.filter(result => result.error).map(result => result.entry.entryId) };
    }

    function applyOperation(operation) {
        if (!operation || typeof operation.type !== "string") {
            throw new TypeError("Invalid Attune operation");
        }
        const calledAt = Date.now();
        return asRemoteChange(() => applyOperationNow(operation, calledAt), operation);
    }

    const itemFor = entryId => readQueue().find(entry => entryIdOf(entry.item) === entryId) ?? null;

    async function applyOperationNow(operation, calledAt) {
        const done = { unavailableEntryIds: [] };
        const fromStart = { isPlaying: true, positionMs: 0 };

        switch (operation.type) {
            case "queue.replace": {
                const entries = operation.entries ?? [];
                const currentEntryId = operation.currentEntryId ?? entries[0]?.entryId ?? null;
                const start = currentEntryId == null
                    ? 0
                    : entries.findIndex(entry => entry.entryId === currentEntryId);
                if (start < 0) throw new Error(`Current queue entry was not found: ${currentEntryId}`);
                const sameCurrent = currentEntryId != null && currentEntryId === getState().currentEntryId;
                const startAt = operation.playback
                    ? { isPlaying: Boolean(operation.playback.isPlaying), positionMs: operation.playback.positionMs ?? 0 }
                    : fromStart;
                return loadQueue(entries.slice(start), sameCurrent ? null : startAt, calledAt);
            }

            case "queue.insert": {
                const queue = readQueue();
                const index = Math.max(0, Math.min(operation.index, queue.length));
                const [found] = await resolveEntries([operation.entry], new Map());
                if (found.error) return { unavailableEntryIds: [operation.entry.entryId] };
                const sound = (await loadSounds([found.id])).get(found.id);
                if (!sound || !sound.isPlayable()) return { unavailableEntryIds: [operation.entry.entryId] };
                const item = makeItem(sound, operation.entry.entryId);
                if (index === 0) {
                    // A new current song: start it, keep the rest after it.
                    await replaceAndStart(sound, operation.entry.entryId, fromStart, calledAt);
                    writeUpcomingItems(queue.map(entry => entry.item));
                    return done;
                }
                const upcoming = queue.slice(1).map(entry => entry.item);
                upcoming.splice(index - 1, 0, item);
                writeUpcomingItems(upcoming);
                return done;
            }

            case "queue.remove": {
                const queue = readQueue();
                const index = queue.findIndex(entry => entryIdOf(entry.item) === operation.entryId);
                if (index < 0) throw new Error(`Queue entry not found: ${operation.entryId}`);
                if (index > 0) {
                    writeUpcomingItems(queue.slice(1).filter(entry => entryIdOf(entry.item) !== operation.entryId).map(entry => entry.item));
                    return done;
                }
                // Removing the current song: move on to the next, or unload.
                const rest = queue.slice(1);
                if (!rest.length) {
                    await unload();
                    return done;
                }
                await startItem(rest[0].item, { isPlaying: getState().playback.isPlaying, positionMs: 0 }, calledAt);
                writeUpcomingItems(rest.slice(1).map(entry => entry.item));
                return done;
            }

            case "queue.move": {
                const queue = readQueue();
                const from = queue.findIndex(entry => entryIdOf(entry.item) === operation.entryId);
                if (from < 0) throw new Error(`Queue entry not found: ${operation.entryId}`);
                if (operation.toIndex < 0 || operation.toIndex >= queue.length) {
                    throw new RangeError("Queue index is out of range");
                }
                const items = queue.map(entry => entry.item);
                const [moved] = items.splice(from, 1);
                items.splice(operation.toIndex, 0, moved);
                if (items[0] === queue[0].item) {
                    writeUpcomingItems(items.slice(1));
                    return done;
                }
                // The current song changed: start the new first item, rest after.
                await startItem(items[0], fromStart, calledAt);
                writeUpcomingItems(items.slice(1));
                return done;
            }

            case "playback.select":
            case "playback.advance": {
                const targetId = operation.entryId ?? operation.targetEntryId;
                const target = itemFor(targetId);
                if (!target) throw new Error(`Playback target is not in the queue: ${targetId}`);
                const wanted = { isPlaying: operation.isPlaying ?? true, positionMs: operation.positionMs ?? 0 };
                const queue = readQueue();
                if (queue.length && target.item === queue[0].item) {
                    // Already current (a song end reaches every client): line up only.
                    await holdPlayback(target.item, wanted, calledAt);
                    return done;
                }
                await startItem(target.item, wanted, calledAt);
                writeUpcomingItems(readQueue().slice(1).map(entry => entry.item));
                return done;
            }

            case "playback.seek": {
                if (operation.entryId !== getState().currentEntryId) {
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

    // ---------------------------------------------------------------------
    // Neutral state and session settings
    // ---------------------------------------------------------------------

    let sessionSettings = null;
    let reportedAutoplay = null;

    function settle({ pause = true } = {}) {
        return asRemoteChange(async () => {
            const key = () => JSON.stringify([readQueue().map(entry => entryIdOf(entry.item)), soundPlaying(currentSound())]);
            await waitUntilQuiet(key, SETTLE_STABLE_MS, SETTLE_TIMEOUT_MS);
            if (!pause) return;
            await holdUntil({
                timeoutMs: CHANGE_TIMEOUT_MS,
                stableMs: SETTLE_PAUSED_MS,
                matches: () => !soundPlaying(currentSound()),
                correct: () => {
                    player.pauseCurrent();
                    return true;
                },
            });
        });
    }

    // SoundCloud's own autoplay ("fallback") is the user's setting; it is
    // only read (never flipped by a session), and its changes are reported.
    const autoplayOn = () => Boolean(player.getState?.("fallbackEnabled"));
    const shuffleOn = () => Boolean(player.getState?.("shuffle"));
    const repeatMode = () => player.getQueueState()?.repeatMode ?? REPEAT.none;

    function keepSessionSettings({ fromUser = false } = {}) {
        const autoplay = autoplayOn();
        if (autoplay !== reportedAutoplay) {
            reportedAutoplay = autoplay;
            sendEvent("Autoplay", { enabled: autoplay });
        }
        // Repeat belongs to the session: a press here is reported and
        // SoundCloud's own repeat is switched off, so it doesn't also loop.
        if (repeatMode() !== REPEAT.none) {
            if (fromUser) sendOperation({ type: "playback.setRepeat", mode: "one" });
            player.setRepeatMode(REPEAT.none);
        }
    }

    function prepareForSession() {
        return asRemoteChange(async () => {
            const previous = {
                autoplay: autoplayOn(),
                repeatMode: repeatMode(),
                shuffle: shuffleOn(),
            };
            while (requestDetails(readQueue())) await detailsRequest;
            sessionSettings = previous;
            reportedAutoplay = previous.autoplay;
            ownAutoplayItem = null;
            adoptedItems = new WeakSet();
            const current = currentItem();
            if (current) adoptedItems.add(current);
            // A session has no repeat or shuffle; autoplay is only read.
            if (previous.repeatMode !== REPEAT.none) player.setRepeatMode(REPEAT.none);
            if (previous.shuffle) player.toggleState("shuffle", false);
            return previous;
        });
    }

    function restoreAfterSession(previous) {
        sessionSettings = null;
        if (!previous || typeof previous !== "object") return Promise.resolve();
        return asRemoteChange(async () => {
            if (previous.repeatMode != null && repeatMode() !== previous.repeatMode) {
                player.setRepeatMode(previous.repeatMode);
            }
            if (Boolean(previous.shuffle) !== shuffleOn()) player.toggleState("shuffle", Boolean(previous.shuffle));
        });
    }

    function setAutoplay(enabled) {
        player.toggleState("fallbackEnabled", enabled === true);
    }

    /**
     * What SoundCloud would play after `entry`'s song: its related tracks,
     * each with SoundCloud's own ID. Empty when it can't tell.
     */
    async function recommend(entry) {
        try {
            const id = await resolveTrack(entry.track);
            const body = await callBody("relatedSounds", { track_id: id }, { limit: STATION_SONGS });
            return (body?.collection ?? [])
                .filter(playable)
                .filter(track => String(track.id) !== id)
                .map(track => withSource(descriptorOf(track), track));
        } catch {
            return [];
        }
    }

    // ---------------------------------------------------------------------
    // Interruptions (advertisements)
    // ---------------------------------------------------------------------

    let interrupted = false;

    const adActive = () => {
        try {
            return Boolean(ads?.isAdBreakActive?.()) || Boolean(player.getState?.("globalPlayLock"));
        } catch {
            return false;
        }
    };

    let adActiveSince = null;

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
     * Advertisements interrupt playback for listeners without a subscription:
     * the runtime steps out, and rejoins afterwards. A song the user starts
     * usually begins with one, so what they did to the queue until it is over
     * is still shared, before the rejoin puts the session's queue back.
     */
    function noteInterruption() {
        const active = adBreakRuns();
        if ((active || interrupted) && !shareQueueChanges() && !active) return true;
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
    let bufferingSince = null;
    let unsubscribe = null;
    let ownAutoplayItem = null;

    function rebase() {
        try {
            const queue = readQueue();
            const known = new Set(baseline ? ids(baseline.queue) : []);
            baseline = stateFromQueue(queue);
            noteSeen(queue);
            // SoundCloud adds a playlist's next song at the end as one
            // finishes, so also during a change of the session's (seen live:
            // the session never got it). It stays unknown here, to be shared.
            if (known.has(baseline.currentEntryId)) {
                const added = new Set(queue
                    .filter(entry => !sessionItems.has(entry.item) && !known.has(entryIdOf(entry.item)))
                    .map(entry => entryIdOf(entry.item)));
                baseline.queue = baseline.queue.filter(entry => !added.has(entry.entryId));
            }
            baselineSettled = !trackLoading(queue);
            keepSessionPlay();
        } catch {
            baseline = null;
            baselineSettled = false;
        }
        userSeeked = false;
    }

    // Items already compared: a song that isn't one of them was just started.
    const seenItems = new WeakSet();
    const noteSeen = queue => queue.forEach(entry => seenItems.add(entry.item));
    let listUntil = 0; // while a started list's songs are coming

    /**
     * A playlist the user starts replaces the session's queue. Verified live
     * (2026-12-31): SoundCloud plays "Next up" songs, which the session's
     * are, before the rest of a list, and adds the list's songs only once
     * those are over. Everyone heard its first song, then the old queue
     * again. So the old songs are taken out and the list's asked for. A song
     * played on its own has no more behind it, and the queue stays. Returns
     * whether songs are still coming.
     */
    function loadStartedList(queue) {
        if (!sessionSettings || !isFn(player.hasMoreAhead) || !isFn(player.pullNext)) return false;
        if (listUntil) {
            if (Date.now() < listUntil && player.hasMoreAhead() && queue.length < LIST_SONGS) return true;
            listUntil = 0;
            return false;
        }
        const item = queue[0]?.item;
        if (!item || item.explicit === true || seenItems.has(item) || !player.hasMoreAhead()) return false;
        seenItems.add(item);
        const songs = queueOf();
        for (let index = songs.length - 1; index > queue[0].index; index -= 1) {
            if (songs.at(index).explicit === true) songs.remove(songs.at(index));
        }
        listUntil = Date.now() + LIST_TIMEOUT_MS;
        player.pullNext(LIST_SONGS - 1);
        return true;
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
     * False while songs' details are still coming.
     */
    function shareQueueChanges() {
        if (applying > 0 || Date.now() < suppressLocalChangesUntil) {
            rebase();
            return true;
        }
        const queue = readQueue();
        // SoundCloud's own autoplay, or (seen live) no current song meanwhile.
        if (!queue.length) return true;
        if (loadStartedList(queue)) {
            scheduleEmit();
            return false;
        }
        if (requestDetails(queue)) return false;
        const before = baseline;
        baseline = stateFromQueue(queue);
        noteSeen(queue);
        baselineSettled = false;
        userSeeked = false;
        if (!before) return true;
        queueOperations(before, baseline).forEach(sendOperation);
        // Pressing play is what brings the advertisement (seen live: the press
        // was lost, and the song paused again afterwards).
        if (!interrupted && !before.playback.isPlaying && baseline.playback.isPlaying) {
            sendOperation({ type: "playback.setPlaying", isPlaying: true });
        }
        return true;
    }

    function emitLocalChanges() {
        if (noteInterruption()) return;
        if (sessionSettings) {
            keepSessionSettings({ fromUser: applying === 0 && Date.now() >= suppressLocalChangesUntil });
        }
        if (applying > 0 || Date.now() < suppressLocalChangesUntil) {
            rebase();
            return;
        }
        sessionPlay = null;

        // Whether the song starts now or after an advertisement isn't known
        // yet; shared now, everyone else would start ahead of this client.
        if (adActive()) {
            requestDetails(readQueue());
            scheduleEmit();
            return;
        }

        // SoundCloud's own autoplay took over after the session's last song:
        // not the session's. Pause it once, report nothing, and let the
        // runtime put the session's song back.
        if (sessionSettings) {
            const current = currentItem();
            if (current && isAutoplayItem(current) && currentSound()) {
                if (ownAutoplayItem !== current) {
                    ownAutoplayItem = current;
                    asRemoteChange(() => setPlaying(false)).catch(() => {});
                    sendEvent("OwnAutoplay");
                }
                rebase();
                return;
            }
        }

        const queue = readQueue();
        if (loadStartedList(queue)) {
            scheduleEmit();
            return;
        }
        if (requestDetails(queue)) return; // emits again when they are there
        const loading = trackLoading(queue);
        if (loading && Date.now() - (bufferingSince ??= Date.now()) < CHANGE_TIMEOUT_MS) {
            scheduleEmit();
            return;
        }
        bufferingSince = null;

        const before = baseline;
        const beforeSettled = baselineSettled;
        const after = stateFromQueue(queue);
        baseline = after;
        noteSeen(queue);
        baselineSettled = !loading;
        if (!before) return;

        const currentChanged = before.currentEntryId !== after.currentEntryId;
        queueOperations(before, after).forEach(sendOperation);

        if (before.playback.isPlaying !== after.playback.isPlaying) {
            sendOperation({ type: "playback.setPlaying", isPlaying: after.playback.isPlaying });
        }

        let sought = false;
        if (!loading) {
            sought = beforeSettled
                ? positionWasSought(before, after)
                : userSeeked && before.currentEntryId === after.currentEntryId;
            userSeeked = false;
        }
        if (sought) {
            sendOperation({ type: "playback.seek", entryId: after.currentEntryId, positionMs: after.playback.positionMs });
        }

        if (currentChanged || sought || before.playback.isPlaying !== after.playback.isPlaying) {
            sendEvent("PlaystateChange", getPlayState());
        }
    }

    function runEmit() {
        try {
            emitLocalChanges();
        } catch (error) {
            sendEvent("Error", `Could not follow SoundCloud's state: ${error.message}`);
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
        rebase();
        unsubscribe = watchPlayer(() => {
            // Keep the `seeked` listener on whatever song is current now: a
            // seek while paused sends no store change, so it is marked from
            // the Sound's own event and the poll reads the new position.
            followSeeks();
            scheduleEmit();
        });
        followSeeks();
        pollTimer = setInterval(() => {
            if (!eventTimer) runEmit();
        }, POSITION_POLL_MS);
    }

    // Track which sound we attached the extra `seeked` listener to.
    let seekedSound = null;
    function followSeeks() {
        const sound = currentSound();
        if (sound === seekedSound) return;
        if (seekedSound && isFn(seekedSound.off)) seekedSound.off("seeked", onSeeked);
        seekedSound = sound;
        if (sound && isFn(sound.on)) sound.on("seeked", onSeeked);
    }
    function onSeeked() {
        if (applying === 0 && Date.now() >= suppressLocalChangesUntil) userSeeked = true;
    }

    // ---------------------------------------------------------------------
    // Legacy methods retained for the current Rust/UI call sites
    // ---------------------------------------------------------------------

    function getPlayState() {
        const [current] = readQueue();
        const loaded = current && currentItem() === current.item && soundReady(current.sound);
        return {
            track: current
                ? { ...withSource(descriptorOf(detailsOf(current.sound) ?? current.sound), current.sound), cover_url: descriptorOf(detailsOf(current.sound) ?? current.sound).coverUrl }
                : null,
            position_ms: loaded ? soundPositionMs(current.sound) : 0,
            timestamp_ms: Date.now(),
            playing: Boolean(loaded) && soundPlaying(current.sound),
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
        await readSubscription();
        // Replaced by a newer copy of this script while starting (seen live):
        // going on would have both share every change, under different IDs.
        if (disposed) return;
        subscribe();
        bridge.ready = true;
        sendEvent("Ready");
        console.info("[Attune] SoundCloud adapter ready");
    }

    async function dispose() {
        disposed = true;
        clearTimeout(eventTimer);
        clearInterval(pollTimer);
        eventTimer = null;
        pollTimer = null;
        unsubscribe?.();
        unsubscribe = null;
        if (seekedSound && isFn(seekedSound.off)) seekedSound.off("seeked", onSeeked);
        seekedSound = null;
        baseline = null;
        sessionSettings = null;
        ownAutoplayItem = null;
        resolvedIdCache.clear();
        soundCache.clear();
        detailsById.clear();
        bridge.ready = false;

        if (window[BRIDGE_KEY] === bridge) delete window[BRIDGE_KEY];
        if (window.bridge === bridge) delete window.bridge;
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
            const id = await resolveTrack(track);
            const sound = (await loadSounds([id])).get(id);
            if (!sound) throw new TrackLookupError(`SoundCloud could not load "${track.title}"`);
            await replaceAndStart(sound, crypto.randomUUID(), null, Date.now());
        }),
        pause: () => asRemoteChange(() => setPlaying(false)),
        resume: () => asRemoteChange(() => setPlaying(true)),
        seek: positionMs => asRemoteChange(() => seek(positionMs)),
        next: () => {
            const next = getState().queue[1];
            if (!next) return Promise.resolve();
            return applyOperation({ type: "playback.advance", targetEntryId: next.entryId, positionMs: 0, isPlaying: true });
        },
        previous: () => asRemoteChange(() => seek(0)),
        addToQueue: tracks => asRemoteChange(async () => {
            if (!readQueue().length) throw new Error("Nothing is playing in SoundCloud");
            const resolved = await Promise.all(tracks.map(async track => {
                const id = await resolveTrack(track);
                return (await loadSounds([id])).get(id);
            }));
            const items = resolved.filter(Boolean).map(sound => makeItem(sound, crypto.randomUUID()));
            writeUpcomingItems([...readQueue().slice(1).map(entry => entry.item), ...items]);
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
            console.error("[Attune] SoundCloud adapter initialization failed", error);
            sendEvent("Error", error?.message ?? String(error));
        }
    }

    return bridge;
})();

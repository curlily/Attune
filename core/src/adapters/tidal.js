/*
 * Attune adapter for TIDAL Desktop.
 *
 * This script runs inside TIDAL's renderer. It deliberately keeps all TIDAL
 * implementation details here; Rust only talks to the shared bridge contract.
 * TIDAL's Redux interfaces are private and may change between app releases, so
 * every discovered dependency is checked before it is used.
 */
(async () => {
    "use strict";

    const BRIDGE_KEY = "__ATTUNE_BRIDGE_V1__";
    const BRIDGE_VERSION = 1;
    const EVENT_BINDING = "__jamEvent";
    const STORE_TIMEOUT_MS = 15_000;
    const SEARCH_TIMEOUT_MS = 12_000;
    const STORE_EVENT_DEBOUNCE_MS = 180;
    // How long a loaded track may take to start before its position and
    // play state are applied anyway.
    // Verified live (2026-12-20): TIDAL took up to 4 s to fetch a song, and
    // sometimes loads it a second time on PLAY.
    const TRACK_START_TIMEOUT_MS = 10_000;
    const TRACK_START_POLL_MS = 25;
    // How often a song that TIDAL replaced while it started is loaded again.
    const RELOAD_ATTEMPTS = 3;
    // Holding a loaded track at the session's state: done once it matched
    // this long; re-applied at most this often; this close counts as a match.
    const TRACK_HOLD_STABLE_MS = 500;
    const TRACK_HOLD_PAUSED_STABLE_MS = 1_000;
    const TRACK_HOLD_RETRY_MS = 100;
    // Longer than a loading track takes to undo a seek (about 230 ms).
    const PAUSED_SEEK_RETRY_MS = 400;
    // How long a jump while a track starts has to last to be the user's seek.
    const USER_SEEK_STABLE_MS = 250;
    const PLAY_STATE_RETRY_MS = 1_000;
    // A second PLAY on a song that hasn't played yet, or that loads after a
    // seek, loads it anew. Verified live (2026-12-30, six apps): 0.5-2.1 s
    // from PLAY to playing. Repeated after 1 s, 4 of 12 songs started late,
    // or not within 5 s.
    const PLAY_START_RETRY_MS = 3_000;
    const TRACK_HOLD_TOLERANCE_MS = 1_000;
    // Waiting for TIDAL's restore after attaching: done once its queue and play
    // state stopped changing for this long (longer while the queue is empty).
    const SETTLE_TIMEOUT_MS = 8_000;
    const SETTLE_STABLE_MS = 1_000;
    const SETTLE_EMPTY_MS = 3_000;
    // A pause after the restore must hold this long (a late auto-resume).
    const SETTLE_PAUSED_MS = 1_500;
    // TIDAL resumes a saved play state only up to this age; so does `settle`.
    const RESTORE_MAX_AGE_MS = 15_000;
    // TIDAL's repeat modes: off, all, one.
    const REPEAT_OFF = 0;
    // Local changes are ignored this long after applying a remote change, to
    // cover its immediate store updates (one debounced event). Keep it short:
    // a 1.2 s window swallowed real song-end advances (verified live). Later
    // echoes match the session and are dropped by the Rust runtime.
    const REMOTE_CHANGE_SUPPRESSION_MS = 300;
    // How near its end the session's last song must be for a new song to
    // count as the app's own autoplay (debounced store reads lag a little).
    const OWN_AUTOPLAY_SLACK_MS = 8_000;
    const SOURCE_CONTEXT = { id: null, type: "UNKNOWN" };

    // Used by every wait below, in place of the page's own.
    const { setTimeout, clearTimeout, stopTimers } = backgroundTimers();

    // A page can be reloaded or the init script can be evaluated more than
    // once. Reuse a compatible installation instead of subscribing twice.
    const existingBridge = window[BRIDGE_KEY];
    if (existingBridge?.version === BRIDGE_VERSION && existingBridge.ready) {
        existingBridge.sendEvent("Ready");
        return existingBridge;
    }

    // No working bridge: the page is just starting. Whether its reload
    // interrupted the music: `settle` then plays on.
    let resumeAfterRestore = silenceReload();

    if (typeof existingBridge?.dispose === "function") {
        await existingBridge.dispose();
    }

    /**
     * Timers that keep time while TIDAL is hidden and paused.
     *
     * Verified live (2026-12-30): after some minutes of that a 25 ms timeout
     * took up to 60 s in the page and 31 ms in a worker. The other apps' pages
     * are kept awake from outside (`awake_in_background`), which TIDAL
     * doesn't take well (see providers.rs).
     *
     * Each timer also runs in the page, and the first one counts: without a
     * worker, or if it dies, waits are as slow as before but still end.
     */
    function backgroundTimers() {
        const page = {
            setTimeout: globalThis.setTimeout.bind(globalThis),
            clearTimeout: globalThis.clearTimeout.bind(globalThis),
        };
        const waiting = new Map();
        let lastId = 0;
        let worker; // undefined: not tried yet; null: none

        const startWorker = () => {
            try {
                const source = `const timers = new Map();
                    onmessage = ({ data: { id, ms } }) => {
                        clearTimeout(timers.get(id));
                        timers.delete(id);
                        if (ms == null) return;
                        timers.set(id, setTimeout(() => { timers.delete(id); postMessage(id); }, ms));
                    };`;
                const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
                const started = new Worker(url);
                started.onmessage = ({ data: id }) => fire(id);
                return started;
            } catch {
                return null;
            }
        };
        const fire = id => {
            const timer = waiting.get(id);
            if (!timer) return;
            cancel(id);
            timer.callback();
        };
        const cancel = id => {
            const timer = waiting.get(id);
            if (!timer) return;
            waiting.delete(id);
            page.clearTimeout(timer.pageTimer);
            worker?.postMessage({ id });
        };

        return {
            setTimeout(callback, ms = 0) {
                if (worker === undefined) worker = startWorker();
                const id = ++lastId;
                waiting.set(id, { callback, pageTimer: page.setTimeout(() => fire(id), ms) });
                worker?.postMessage({ id, ms });
                return id;
            },
            clearTimeout: cancel,
            // What still waits goes on in the page.
            stopTimers() {
                worker?.terminate();
                worker = null;
            },
        };
    }

    /**
     * Attaching reloads TIDAL, but its sound comes from a process of its own
     * (TIDALPlayer.exe) that plays on meanwhile. The new page's player sets
     * that to full volume as it's created, and the user's volume only comes
     * with the next song it plays: the music was loud for up to 2 s, until
     * the restored song was loaded (from TIDAL's player.log, 2.49).
     *
     * This runs before TIDAL's own scripts, so its pause arrives first.
     * TIDAL also saved whether it was playing (`_TIDAL_<user>playerState`,
     * see `TIDAL_BEFORE_RELOAD` in providers.rs) and would resume by itself;
     * marked paused, it only loads the song where it was. Returns whether
     * it was playing.
     */
    function silenceReload() {
        try {
            window.NativePlayerComponent?.Player().pause();
        } catch {
            // Not TIDAL's shape: `settle` still takes over.
        }
        let wasPlaying = false;
        try {
            for (let index = 0; index < localStorage.length; index++) {
                const key = localStorage.key(index);
                if (!key || !/^_TIDAL_.*playerState$/.test(key)) continue;
                const saved = JSON.parse(localStorage.getItem(key) ?? "null");
                if (saved?.currentlyPlaying !== true) continue;
                // Another account's, or from long ago, isn't this reload's.
                if (Date.now() - saved.setTime < RESTORE_MAX_AGE_MS) wasPlaying = true;
                localStorage.setItem(key, JSON.stringify({ ...saved, currentlyPlaying: false }));
            }
        } catch {
            // No storage, or not TIDAL's shape: `settle` still pauses.
        }
        return wasPlaying;
    }

    // ---------------------------------------------------------------------
    // Runtime resource discovery
    // ---------------------------------------------------------------------

    const scriptUrls = new Set();

    function rememberScript(url) {
        if (typeof url === "string" && url.endsWith(".js")) {
            scriptUrls.add(url);
        }
    }

    performance.getEntriesByType("resource").forEach(entry => {
        rememberScript(entry.name);
    });

    const resourceObserver = new PerformanceObserver(entries => {
        entries.getEntries().forEach(entry => rememberScript(entry.name));
    });
    resourceObserver.observe({ type: "resource", buffered: true });

    function getScriptUrls() {
        document.querySelectorAll("script[src]").forEach(script => {
            rememberScript(script.src);
        });
        return [...scriptUrls];
    }

    async function importTidalModules() {
        const modules = [];

        for (const url of getScriptUrls()) {
            try {
                modules.push(await import(url));
            } catch {
                // Most page assets are not useful JS modules. Ignore them.
            }
        }

        return modules;
    }

    // ---------------------------------------------------------------------
    // TIDAL store discovery
    // ---------------------------------------------------------------------

    let store = null;
    let openApi = null;
    let getPlayerPosition = null;
    let storeUnsubscribe = null;
    let storeEventTimer = null;
    let pendingStoreState = null;
    let previousStoreState = null;
    let suppressLocalChangesUntil = 0;

    const entryIdByQueueUid = new Map();
    const trackCache = new Map();
    const resolvedTrackCache = new Map();
    // TIDAL product ID -> the session's descriptor of the song Attune put
    // there, for when TIDAL has no metadata for it.
    const sessionTracks = new Map();

    function rememberSessionTrack(productId, track) {
        if (!track || typeof track.title !== "string") return;
        sessionTracks.set(String(productId), {
            title: track.title,
            artists: Array.isArray(track.artists) ? track.artists : [],
            isrc: track.isrc ?? null,
            album: track.album ?? null,
            durationMs: Number.isFinite(track.durationMs) ? track.durationMs : null,
            coverUrl: track.coverUrl ?? null,
        });
    }

    function isReduxStore(candidate) {
        return candidate &&
            typeof candidate.getState === "function" &&
            typeof candidate.dispatch === "function" &&
            typeof candidate.subscribe === "function";
    }

    // TIDAL's client for its open API (an RTK Query API object). Found by its
    // reducer path, not by minified export names. Optional: without it,
    // tracks are found by text search only.
    function findOpenApi(modules) {
        for (const module of modules) {
            for (const exported of Object.values(module)) {
                try {
                    if (exported && typeof exported === "object" &&
                        exported.reducerPath === "tidalOpenPlatformApi" &&
                        typeof exported.endpoints?.getTracks?.initiate === "function") {
                        return exported;
                    }
                } catch {
                    // A getter on some export may throw. Ignore it.
                }
            }
        }
        return null;
    }

    // TIDAL's player SDK exports a getter for the active player's position
    // (`return x.activePlayer?.getPosition()??0`), found by that code.
    // Optional: the store's position is used without it.
    function findPlayerPosition(modules) {
        for (const module of modules) {
            for (const exported of Object.values(module)) {
                if (typeof exported !== "function") continue;
                const source = Function.prototype.toString.call(exported);
                if (source.length < 200 && source.includes(".activePlayer?.getPosition()")) return exported;
            }
        }
        return null;
    }

    async function discoverStore() {
        const modules = await importTidalModules();
        openApi ??= findOpenApi(modules);
        getPlayerPosition ??= findPlayerPosition(modules);
        for (const module of modules) {
            for (const exported of Object.values(module)) {
                if (typeof exported !== "function") continue;

                // This string is the semantic signature of TIDAL's global
                // store accessor in the build we inspected. The export name
                // and hashed bundle filename are intentionally not assumed.
                const source = Function.prototype.toString.call(exported);
                if (!source.includes("No global store set")) continue;

                try {
                    const candidate = exported();
                    if (isReduxStore(candidate)) return candidate;
                } catch {
                    // The accessor may be present before the store is created.
                }
            }
        }

        throw new Error("Could not discover TIDAL's Redux store");
    }

    async function waitForStore() {
        const deadline = performance.now() + STORE_TIMEOUT_MS;
        let lastError;

        while (performance.now() < deadline) {
            try {
                store = await discoverStore();
                return store;
            } catch (error) {
                lastError = error;
                await new Promise(resolve => setTimeout(resolve, 200));
            }
        }

        throw new Error(`Timed out waiting for TIDAL's Redux store: ${lastError?.message ?? "unknown error"}`);
    }

    function dispatch(type, payload) {
        if (!store) throw new Error("TIDAL store is not initialized");
        store.dispatch(payload === undefined ? { type } : { type, payload });
    }

    /**
     * Resolve to true once `predicate(state)` holds, or false after
     * `timeoutMs`. Checked on every store change rather than on a timer.
     *
     * Verified live: while TIDAL's window is hidden and nothing plays,
     * Chromium runs the page's timers once a second (a 25 ms timeout took
     * 1000 ms), so polling waits took up to a second each step. Store
     * changes come from TIDAL's own media and network events and aren't
     * delayed.
     */
    function waitFor(predicate, timeoutMs) {
        return new Promise(resolve => {
            let done = false;
            let timer = null;
            let unsubscribe = () => {};
            const holds = () => {
                try {
                    return Boolean(store && predicate(store.getState()));
                } catch {
                    return false;
                }
            };
            const finish = value => {
                if (done) return;
                done = true;
                clearTimeout(timer);
                unsubscribe();
                resolve(value);
            };
            if (holds()) return finish(true);
            unsubscribe = store.subscribe(() => {
                if (holds()) finish(true);
            });
            timer = setTimeout(() => finish(holds()), timeoutMs);
        });
    }

    function getMediaItem(state, productId) {
        const record = state?.content?.mediaItems?.[String(productId)];
        return record?.item ?? record?.mediaItem ?? record ?? null;
    }

    // ---------------------------------------------------------------------
    // Track metadata and matching
    // ---------------------------------------------------------------------

    // A recording could not be identified (no match, search timed out, or
    // TIDAL couldn't load it). Unlike other failures this is expected and per-track: the rest of
    // the queue can still be loaded.
    class TrackLookupError extends Error {
        constructor(message) {
            super(message);
            this.name = "TrackLookupError";
        }
    }

    // Structured bridge error understood by Rust (Error::TrackUnavailable).
    function trackUnavailableError(failures) {
        const error = new Error(
            "Track unavailable on TIDAL: " + failures.map(failure => failure.error.message).join("; "),
        );
        error.code = "trackUnavailable";
        error.details = { entryIds: failures.map(failure => failure.entry.entryId) };
        return error;
    }

    // Finding songs is shared by all adapters (matcher.js).
    const matcher = globalThis.__ATTUNE_MATCHER__;

    function artistNames(item) {
        const artists = item?.artists ?? item?.artist ?? [];
        if (!Array.isArray(artists)) return [];
        return artists
            .map(artist => typeof artist === "string" ? artist : artist?.name)
            .filter(Boolean);
    }

    function toTrackDescriptor(item, productId) {
        if (!item || typeof item.title !== "string") {
            throw new Error(`TIDAL metadata unavailable for track ${productId}`);
        }

        const durationMs = Number.isFinite(item.durationMs)
            ? Math.round(item.durationMs)
            : Number.isFinite(item.duration)
                ? Math.round(item.duration * 1000)
                : null;

        return {
            title: item.title,
            artists: artistNames(item),
            isrc: item.isrc ?? null,
            album: item.album?.title ?? item.albumTitle ?? null,
            durationMs,
            coverUrl: coverUrlOf(item.album?.cover, 160),
        };
    }

    // TIDAL's API gives album covers as a UUID; its image server takes the
    // UUID with slashes instead of dashes.
    function coverUrlOf(cover, size) {
        return typeof cover === "string" && cover
            ? `https://resources.tidal.com/images/${cover.replaceAll("-", "/")}/${size}x${size}.jpg`
            : null;
    }

    function getTrackDescriptor(productId, state = store.getState()) {
        const key = String(productId);
        if (trackCache.has(key)) return trackCache.get(key);

        const item = getMediaItem(state, key);
        // A track Attune queued but TIDAL hasn't loaded (yet): describe it
        // as the session does. Throwing here failed every state read, and
        // so every remote change, while it was queued (seen in a log: a
        // song another TIDAL listener added, unknown to this TIDAL).
        if (!item && sessionTracks.has(key)) return sessionTracks.get(key);
        const descriptor = toTrackDescriptor(item, key);
        trackCache.set(key, descriptor);
        return descriptor;
    }

    // Result IDs of a completed search, or null while it is missing/loading.
    // A finished search with no hits is an empty list with `loading: false`
    // (verified live); treat only an explicit `false` as finished.
    function getSearchResultIds(query) {
        const key = `search/tracks/${encodeURIComponent(query)}`;
        const list = store.getState()?.content?.trackLists?.[key];
        const page = list?.sorted?.defaultSort;
        const ids = page?.items;
        if (!Array.isArray(ids)) return null;
        if (ids.length > 0 || page.loading === false) return ids;
        return null;
    }

    // TIDAL keeps only its latest search: dispatching SEARCH_FOR while another
    // search is in flight cancels the earlier one (verified live). Run them
    // strictly one at a time.
    let searchQueue = Promise.resolve();

    function searchTrackIds(query) {
        const run = searchQueue.then(() => searchTrackIdsNow(query));
        searchQueue = run.catch(() => {});
        return run;
    }

    async function searchTrackIdsNow(query) {
        const existing = getSearchResultIds(query);
        if (existing) return existing;

        dispatch("search/SEARCH_FOR", {
            query,
            limit: 20,
            offset: 0,
            types: ["TRACKS"],
        });

        if (await waitFor(() => getSearchResultIds(query) != null, SEARCH_TIMEOUT_MS)) {
            return getSearchResultIds(query);
        }
        throw new TrackLookupError(`TIDAL search timed out for "${query}"`);
    }

    // -----------------------------------------------------------------
    // ISRC lookup through TIDAL's open API (verified live, TIDAL 2.48)
    // -----------------------------------------------------------------
    //
    // `GET /tracks?filter[isrc]=a,b,…&include=artists,albums` takes at most
    // 20 values (more is a 400 INVALID_ARRAY_LENGTH) and answered 20 in
    // 360 ms, where each text search takes about 500 ms and has to wait for
    // the previous one. Results come back in any order; one ISRC can have
    // several tracks (single and album). Lookups may run in parallel.

    const ISRC_BATCH_SIZE = 20;
    const MEDIA_ITEM_TIMEOUT_MS = 8_000;
    // ISRC -> Promise<candidates[]>
    const isrcCandidates = new Map();

    const normalizeIsrc = matcher.normalizeIsrc;

    // ISO 8601 durations as the open API gives them ("PT3M41S").
    function isoDurationMs(value) {
        const match = /^PT(?:(\d+(?:\.\d+)?)H)?(?:(\d+(?:\.\d+)?)M)?(?:(\d+(?:\.\d+)?)S)?$/.exec(String(value ?? ""));
        if (!match) return null;
        const [hours, minutes, seconds] = match.slice(1).map(part => Number(part ?? 0));
        return Math.round(((hours * 60 + minutes) * 60 + seconds) * 1000);
    }

    // Open API result (JSON:API) -> candidates with the same descriptor
    // shape as TIDAL's media items.
    function candidatesFromDocument(document) {
        const included = new Map((document?.included ?? []).map(item => [`${item.type}:${item.id}`, item]));
        const related = (track, name) => (track.relationships?.[name]?.data ?? [])
            .map(link => included.get(`${link.type}:${link.id}`))
            .filter(Boolean);
        return (document?.data ?? [])
            .filter(track => track?.type === "tracks" && track.attributes)
            .map(track => ({
                productId: String(track.id),
                streamable: !Array.isArray(track.attributes.availability) ||
                    track.attributes.availability.includes("STREAM"),
                track: {
                    title: track.attributes.title,
                    artists: related(track, "artists").map(artist => artist.attributes?.name).filter(Boolean),
                    isrc: track.attributes.isrc ?? null,
                    album: related(track, "albums")[0]?.attributes?.title ?? null,
                    durationMs: isoDurationMs(track.attributes.duration),
                },
            }));
    }

    async function fetchIsrcBatch(isrcs) {
        const countryCode = store.getState()?.session?.countryCode;
        const result = await store.dispatch(openApi.endpoints.getTracks.initiate(
            { countryCode, filter: { isrc: isrcs }, include: ["artists", "albums"] },
            { subscribe: false },
        ));
        if (result?.error) {
            throw new Error(`TIDAL ISRC lookup failed: ${JSON.stringify(result.error).slice(0, 200)}`);
        }
        return candidatesFromDocument(result?.data);
    }

    /**
     * Look up ISRCs not looked up before, in batches. Fills `isrcCandidates`;
     * a failed batch leaves an empty list for its ISRCs (text search then
     * takes over).
     */
    function prefetchIsrcs(values) {
        if (!openApi) return;
        const wanted = [...new Set(values.map(normalizeIsrc).filter(Boolean))]
            .filter(isrc => !isrcCandidates.has(isrc));
        for (let start = 0; start < wanted.length; start += ISRC_BATCH_SIZE) {
            const batch = wanted.slice(start, start + ISRC_BATCH_SIZE);
            const request = fetchIsrcBatch(batch).catch(error => {
                console.warn("[Attune]", error.message);
                return [];
            });
            batch.forEach(isrc => isrcCandidates.set(isrc, request.then(candidates =>
                candidates.filter(candidate => normalizeIsrc(candidate.track.isrc) === isrc))));
        }
    }

    /**
     * The TIDAL track for `track` by its ISRC, or null. An exact ISRC is the
     * same recording even when the titles differ between services; among
     * several releases (single, album) the matcher picks one.
     */
    async function resolveByIsrc(track) {
        const isrc = normalizeIsrc(track.isrc);
        if (!isrc || !openApi) return null;
        prefetchIsrcs([isrc]);
        const candidates = (await isrcCandidates.get(isrc)).filter(candidate => candidate.streamable);
        return matcher.pickByIsrc(track, candidates);
    }

    /**
     * Make sure TIDAL has its own metadata for these tracks
     * (`content.mediaItems`). The player can't load a queue element without
     * it. `content/LOAD_SINGLE_MEDIA_ITEM` fetches one (150 ms for three in
     * parallel, verified live). Resolves to the IDs still missing.
     */
    async function ensureMediaItems(productIds) {
        const present = id => getMediaItem(store.getState(), id) != null;
        const missing = [...new Set(productIds.map(String))].filter(id => !present(id));
        if (!missing.length) return [];
        missing.forEach(id => dispatch("content/LOAD_SINGLE_MEDIA_ITEM", { id, itemType: "track" }));
        await waitFor(() => missing.every(present), MEDIA_ITEM_TIMEOUT_MS);
        return missing.filter(id => !present(id));
    }

    async function resolveTrack(track) {
        // Another TIDAL listener's ID is only good if this TIDAL can load
        // it (another country's catalog may not have it); otherwise find
        // the song here like any other.
        const known = matcher.knownId(track, "Tidal");
        if (known && (await ensureMediaItems([known])).length === 0) return known;

        const key = matcher.cacheKey(track);
        if (resolvedTrackCache.has(key)) return resolvedTrackCache.get(key);

        // The exact recording by ISRC first; text search if that finds
        // nothing TIDAL can play.
        const byIsrc = await resolveByIsrc(track);
        if (byIsrc && (await ensureMediaItems([byIsrc.productId])).length === 0) {
            resolvedTrackCache.set(key, byIsrc.productId);
            return byIsrc.productId;
        }

        // Equal scores keep TIDAL's order: the same recording is on the
        // single and the album (same ISRC, title, artists, length), and
        // rejecting ties as ambiguous was why "Shoong!" was never found
        // (verified live).
        const best = await matcher.searchText(track, searchCandidates, { idOf: candidate => candidate.productId });
        if (!best) {
            throw new TrackLookupError(`No matching TIDAL recording found for "${track.title}"`);
        }
        resolvedTrackCache.set(key, best.productId);
        // The open API's descriptor has no cover; the store's is read later.
        if (best.fromStore) trackCache.set(best.productId, best.track);
        return best.productId;
    }

    /** Ranked, playable candidates for a text query. */
    async function searchCandidates(query) {
        if (openApi?.endpoints?.getSearchResults?.initiate) {
            try {
                return await searchOpenApi(query);
            } catch (error) {
                if (error instanceof TrackLookupError) throw error;
                console.warn("[Attune] TIDAL open API search failed; using the app's search", error?.message);
            }
        }
        return searchStore(query);
    }

    // The app's own search (`search/SEARCH_FOR`), one at a time.
    async function searchStore(query) {
        const ids = await searchTrackIds(query);
        const state = store.getState();
        return ids.map(value => {
            const productId = typeof value === "object"
                ? value.id ?? value.mediaItemId
                : value;
            if (productId == null) return null;

            const item = getMediaItem(state, productId);
            if (!item || item.streamReady === false) return null;

            try {
                return {
                    productId: String(productId),
                    track: toTrackDescriptor(item, productId),
                    fromStore: true,
                };
            } catch {
                return null;
            }
        }).filter(Boolean);
    }

    // -----------------------------------------------------------------
    // Text search through TIDAL's open API (verified live, TIDAL 2.48)
    // -----------------------------------------------------------------
    //
    // `GET /searchResults?filter[query]=…&include=tracks,tracks.artists,
    // tracks.albums` answers with TIDAL's ranking (the `tracks` relationship,
    // 20 per page) and every track's title, ISRC, length, availability,
    // artists and albums, in about 400 ms. Unlike `search/SEARCH_FOR`,
    // which cancels a search still in flight, these run in parallel: 20 at
    // once took 670 ms, and the right song ranked first for 19 of 20 (the
    // 20th isn't on TIDAL). `/searchResults/{query}/relationships/tracks`
    // wants an opaque search ID, not the query (400 INVALID_RESOURCE_ID).
    const OPEN_SEARCH_CONCURRENCY = 6;
    let openSearchesRunning = 0;
    const openSearchWaiting = [];

    async function withOpenSearchSlot(run) {
        while (openSearchesRunning >= OPEN_SEARCH_CONCURRENCY) {
            await new Promise(resolve => openSearchWaiting.push(resolve));
        }
        openSearchesRunning += 1;
        try {
            return await run();
        } finally {
            openSearchesRunning -= 1;
            openSearchWaiting.shift()?.();
        }
    }

    function searchOpenApi(query) {
        return withOpenSearchSlot(async () => {
            const countryCode = store.getState()?.session?.countryCode;
            const request = store.dispatch(openApi.endpoints.getSearchResults.initiate(
                {
                    countryCode,
                    filter: { query },
                    include: ["tracks", "tracks.artists", "tracks.albums"],
                    explicitFilter: "INCLUDE",
                },
                { subscribe: false },
            ));
            const timeout = new Promise((_, reject) => setTimeout(
                () => reject(new TrackLookupError(`TIDAL search timed out for "${query}"`)),
                SEARCH_TIMEOUT_MS,
            ));
            const result = await Promise.race([request, timeout]);
            if (result?.error) {
                throw new Error(`TIDAL search failed: ${JSON.stringify(result.error).slice(0, 200)}`);
            }
            const document = result?.data;
            const ranking = document?.data?.[0]?.relationships?.tracks?.data;
            if (!Array.isArray(ranking)) throw new Error("TIDAL's search returned an unexpected response");
            const tracks = (document.included ?? []).filter(item => item?.type === "tracks");
            const byId = new Map(candidatesFromDocument({ data: tracks, included: document.included })
                .map(candidate => [candidate.productId, candidate]));
            return ranking
                .map(link => byId.get(String(link.id)))
                .filter(candidate => candidate?.streamable);
        });
    }

    // Resolve every entry independently. Entries already in TIDAL's queue
    // (`known`: entryId -> product ID) need no search. Lookup failures are
    // returned per entry; any other error (e.g. the store disappeared) is
    // rethrown.
    async function resolveEntries(entries, known) {
        // One ISRC request per 20 songs, instead of a search each.
        prefetchIsrcs(entries
            .filter(entry => !known.has(entry.entryId))
            .map(entry => entry.track?.isrc));
        return Promise.all(entries.map(async entry => {
            const loadedProductId = known.get(entry.entryId);
            if (loadedProductId != null) return { entry, productId: loadedProductId };
            try {
                const productId = await resolveTrack(entry.track);
                rememberSessionTrack(productId, entry.track);
                return { entry, productId };
            } catch (error) {
                if (error instanceof TrackLookupError) return { entry, error };
                throw error;
            }
        }));
    }

    // ---------------------------------------------------------------------
    // Queue normalization and stable entry identity
    // ---------------------------------------------------------------------

    function queueElements(state) {
        const queue = state?.playQueue;
        const elements = Array.isArray(queue?.elements) ? queue.elements : [];
        const currentIndex = Number.isInteger(queue?.currentIndex)
            ? Math.max(0, Math.min(queue.currentIndex, elements.length))
            : 0;

        // TIDAL retains played entries before currentIndex. Attune's queue is
        // current-first, so those history entries are intentionally excluded.
        return elements.slice(currentIndex);
    }

    function mediaItemId(queueElement) {
        return queueElement?.mediaItemId ??
            queueElement?.mediaProduct?.productId ??
            queueElement?.item?.id ?? null;
    }

    // Queue elements Attune writes carry the session entry ID in their uid,
    // so they keep it across a bridge reload (TIDAL saves its queue, uids
    // included). TIDAL itself only parses uids starting with `pq__` in its
    // cloud queue code, as keys it may not know; ours keep that prefix.
    const ATTUNE_UID_PREFIX = "pq__attune__";

    function uidForEntry(entryId) {
        return ATTUNE_UID_PREFIX + entryId;
    }

    function makeEntryId(queueElement, productId, index) {
        const uid = queueElement?.uid;
        // A kept current element may carry an older entry's uid; the
        // mapping made when keeping it wins.
        if (uid != null && entryIdByQueueUid.has(String(uid))) {
            return entryIdByQueueUid.get(String(uid));
        }
        if (typeof uid === "string" && uid.startsWith(ATTUNE_UID_PREFIX)) {
            return uid.slice(ATTUNE_UID_PREFIX.length);
        }
        const key = uid != null ? String(uid) : `${productId ?? "unknown"}:${index}`;

        if (!entryIdByQueueUid.has(key)) {
            entryIdByQueueUid.set(key, crypto.randomUUID());
        }
        return entryIdByQueueUid.get(key);
    }

    function makeQueueEntry(queueElement, index, state) {
        const productId = mediaItemId(queueElement);
        if (productId == null) {
            throw new Error("TIDAL queue entry has no media item ID");
        }

        return {
            entryId: makeEntryId(queueElement, productId, index),
            // Other TIDAL users play this exact track without a search.
            track: { ...getTrackDescriptor(productId, state), provider: "Tidal", providerTrackId: String(productId) },
        };
    }

    // `latestCurrentTime` is not live: it is the position at
    // `latestCurrentTimeSyncTimestamp` (epoch ms), updated only on play,
    // pause, seek and track changes (verified live). Report that pair so
    // receivers extrapolate from the right moment.
    const MAX_SYNC_SKEW_MS = 24 * 60 * 60 * 1000;

    // Verified live: `playbackState` leaves PLAYING while a track loads, and
    // `desiredPlaybackState` can be PLAYING after a PAUSE action (a STALLED
    // or PLAYING report from the player after it sets it back). Neither
    // alone is reliable. From TIDAL's reducer (TIDAL 2.48): only PAUSE, STOP
    // and SET_DESIRED_PAUSE_STATE set the desired state to NOT_PLAYING, and
    // the player confirms with `playbackState` up to a second later
    // (verified live). Reading PLAYING meanwhile published our own pause as
    // the user's, a second late. So a requested pause wins; otherwise trust
    // the explicit states, and the intended one in between (loading,
    // stalled).
    function isPlaying(controls) {
        if (controls.desiredPlaybackState === "NOT_PLAYING") return false;
        if (controls.playbackState === "PLAYING") return true;
        if (controls.playbackState === "PAUSED") return false;
        if (typeof controls.desiredPlaybackState === "string") {
            return controls.desiredPlaybackState === "PLAYING";
        }
        return false;
    }

    function getPlayback(state) {
        const controls = state?.playbackControls ?? {};
        const positionSeconds = Number(controls.latestCurrentTime ?? 0);
        const now = Date.now();
        const syncedAt = Number(controls.latestCurrentTimeSyncTimestamp);
        // Guard against a different unit or a missing value in other builds.
        const plausible = Number.isFinite(syncedAt) && Math.abs(now - syncedAt) < MAX_SYNC_SKEW_MS;
        return {
            isPlaying: isPlaying(controls),
            positionMs: Number.isFinite(positionSeconds)
                ? Math.max(0, Math.round(positionSeconds * 1000))
                : 0,
            positionCapturedAtMs: plausible ? syncedAt : now,
        };
    }

    // TIDAL queue elements as Attune sees them: current first, no history.
    function currentQueueElements(reduxState) {
        const rawEntries = queueElements(reduxState);
        const activeProductId = reduxState?.playbackControls?.mediaProduct?.productId;

        // A track can be started directly, outside the existing play queue.
        // In that case expose it as the current entry and retain the queue as
        // upcoming items instead of reporting the old queue head as current.
        if (activeProductId != null &&
            String(mediaItemId(rawEntries[0])) !== String(activeProductId)) {
            rawEntries.unshift({
                uid: `active:${activeProductId}`,
                mediaItemId: activeProductId,
            });
        }
        return rawEntries;
    }

    // Session entry ID -> TIDAL product ID for everything in TIDAL's queue.
    function loadedProductIds() {
        const known = new Map();
        currentQueueElements(store.getState()).forEach((element, index) => {
            const productId = mediaItemId(element);
            if (productId != null) known.set(makeEntryId(element, productId, index), String(productId));
        });
        return known;
    }

    function stateFromRedux(reduxState) {
        const rawEntries = currentQueueElements(reduxState);
        const queue = rawEntries.map((entry, index) => makeQueueEntry(entry, index, reduxState));
        return {
            queue,
            currentEntryId: queue[0]?.entryId ?? null,
            playback: playbackOf(reduxState),
        };
    }

    function getState() {
        return stateFromRedux(store.getState());
    }

    // ---------------------------------------------------------------------
    // Incremental queue edits (the current track keeps playing)
    // ---------------------------------------------------------------------
    //
    // Verified live on TIDAL Desktop (playQueue.type "local"):
    // - ADD_AT_INDEX {context, index, mediaItemIds} inserts before an absolute
    //   element index (history included) without moving currentIndex.
    // - REMOVE_ELEMENT {uid} removes a non-current element.
    // - MOVE_TRACK {fromIndex, toIndex} inserts at toIndex, then removes the
    //   original, and may give the moved element a new uid.
    // Replacing the whole queue instead restarts the current track.

    // The Attune queue as positions in TIDAL's element list, or null when it
    // isn't a direct view (another queue type, or a track playing outside
    // the queue). Callers then fall back to replacing the queue.
    function directQueue() {
        const reduxState = store.getState();
        const queue = reduxState?.playQueue;
        if (queue?.type !== "local" || !Number.isInteger(queue.currentIndex)) return null;
        const elements = queueElements(reduxState);
        if (currentQueueElements(reduxState).length !== elements.length) return null;
        return { base: queue.currentIndex, elements };
    }

    function positionOf(view, entryId) {
        return view.elements.findIndex(
            (element, index) => makeEntryId(element, mediaItemId(element), index) === entryId,
        );
    }

    function rememberElementAt(absoluteIndex, entryId) {
        const uid = store.getState()?.playQueue?.elements?.[absoluteIndex]?.uid;
        if (uid != null) entryIdByQueueUid.set(String(uid), entryId);
    }

    /** Insert one entry after the current track. Null if not possible here. */
    async function insertUpcoming(entry, index) {
        const view = directQueue();
        if (!view || index < 1 || index > view.elements.length) return null;
        const [resolved] = await resolveEntries([entry], loadedProductIds());
        if (resolved.error) return { unavailableEntryIds: [entry.entryId] };
        // As when replacing the queue: the player can't load an element
        // TIDAL has no metadata for.
        if ((await ensureMediaItems([resolved.productId])).length) {
            return { unavailableEntryIds: [entry.entryId] };
        }
        setRemoteMutationWindow();
        dispatch("playQueue/ADD_AT_INDEX", {
            context: SOURCE_CONTEXT,
            index: view.base + index,
            mediaItemIds: [resolved.productId],
        });
        rememberElementAt(view.base + index, entry.entryId);
        return { unavailableEntryIds: [] };
    }

    /** Remove an upcoming entry. Null if not possible here. */
    function removeUpcoming(entryId) {
        const view = directQueue();
        const position = view ? positionOf(view, entryId) : -1;
        const uid = position >= 1 ? view.elements[position].uid : null;
        if (uid == null) return null;
        dispatch("playQueue/REMOVE_ELEMENT", { uid });
        return { unavailableEntryIds: [] };
    }

    /** Move an upcoming entry to another upcoming position. Null if not possible here. */
    function moveUpcoming(entryId, toIndex) {
        const view = directQueue();
        const from = view ? positionOf(view, entryId) : -1;
        if (from < 1 || toIndex < 1 || toIndex >= view.elements.length) return null;
        if (from !== toIndex) {
            const target = view.base + toIndex;
            // MOVE_TRACK inserts before removing, so a forward move targets
            // one past the final position.
            dispatch("playQueue/MOVE_TRACK", {
                fromIndex: view.base + from,
                toIndex: from < toIndex ? target + 1 : target,
            });
            rememberElementAt(target, entryId);
        }
        return { unavailableEntryIds: [] };
    }

    // ---------------------------------------------------------------------
    // Playback and queue actions
    // ---------------------------------------------------------------------

    // Remote changes being applied. Verified live (2026-12-10): looking up
    // the songs after the current one took longer than the suppression
    // window, and the one song loaded so far was published as the user's
    // queue: the session went from 81 songs to 12.
    let applying = 0;
    // TIDAL's state before a song the user started during such a lookup.
    let takenOverFrom = null;

    function setRemoteMutationWindow() {
        suppressLocalChangesUntil = Date.now() + REMOTE_CHANGE_SUPPRESSION_MS;
    }

    /**
     * After a remote change: compare later store changes with the state it
     * produced, not with the state before it.
     *
     * Verified live: TIDAL's store keeps changing for about a second after
     * a PAUSE or CLEAR_QUEUE (player confirmations, other slices), which kept
     * pushing the 180 ms debounce back until the suppression window had
     * passed. The one comparison then made was against the state from
     * before the change, so the change itself was published as the user's.
     */
    function rebaseLocalChanges() {
        if (!store) return;
        keepSuppressedSeek(previousStoreState, store.getState());
        clearTimeout(storeEventTimer);
        storeEventTimer = null;
        pendingStoreState = null;
        previousStoreState = store.getState();
        noteActiveTrack(previousStoreState);
        setRemoteMutationWindow();
    }

    function setPlaying(isPlaying) {
        dispatch(isPlaying ? "playbackControls/PLAY" : "playbackControls/PAUSE");
    }

    /**
     * Before resuming: put the player where the store (and so the session)
     * says it is paused.
     *
     * Verified live: on a track loaded paused ("prefetched"), PLAY reloads
     * the track from the player's position, and then TIDAL's play saga
     * sometimes loads it once more, from 0 (seen with every song loaded
     * right after another one had played). A seek right before PLAY covers
     * the first; the hold in `playback.setPlaying` catches the second.
     * `startLoadedTrack` leaves the store at the session's position.
     */
    function alignPlayerBeforePlay() {
        if (!store) return;
        const state = store.getState();
        const playback = getPlayback(state);
        if (playback.isPlaying || !state?.playbackControls?.mediaProduct) return;
        // Not only when the player's position looks wrong: that position
        // is cached by the SDK and was right in runs that still started at
        // 0. While paused, a seek to the same spot can't be heard.
        seek(playback.positionMs);
    }

    // Where Attune's last seek should land, so the position jump it causes
    // isn't taken for the user's. Verified live: TIDAL writes the new
    // position only once the player has sought, up to a second later.
    const OWN_SEEK_MEMORY_MS = 5_000;
    // TIDAL's store can take a seek back (see `noteStorePosition`), after
    // 60-130 ms; a user seeking back takes longer.
    const BOUNCE_MS = 500;
    let ownSeek = null;

    function seek(positionMs, { own = true } = {}) {
        if (!Number.isFinite(positionMs) || positionMs < 0) {
            throw new TypeError("positionMs must be a non-negative number");
        }
        if (own) {
            const fromMs = store ? livePositionMs(getPlayback(store.getState())) : null;
            ownSeek = { positionMs, fromMs, at: Date.now() };
            // While it plays the player seeks at once.
            if (store?.getState()?.playbackControls?.playbackState !== "PLAYING") {
                jumpTargets = [...jumpTargets.slice(-19), positionMs];
            }
        }
        // TIDAL's internal seek action uses seconds, while Attune uses ms.
        dispatch("playbackControls/SEEK", positionMs / 1000);
    }

    function isOwnSeek(playback) {
        if (!ownSeek || Date.now() - ownSeek.at > OWN_SEEK_MEMORY_MS) return false;
        // Carried out at once the song has played on since; carried out late
        // (verified live 2026-12-20: 1.2 s, a song still loading) it is
        // where the seek aimed.
        const playedSince = playback.isPlaying ? Math.max(0, playback.positionCapturedAtMs - ownSeek.at) : 0;
        return playback.positionMs >= ownSeek.positionMs - TRACK_HOLD_TOLERANCE_MS &&
            playback.positionMs <= ownSeek.positionMs + playedSince + TRACK_HOLD_TOLERANCE_MS;
    }

    /**
     * Whether TIDAL is back where it was before Attune's last seek, too soon
     * for the user to have done it. Verified live (2026-12-30): 1 of 20
     * seeks of the session's was sent back to everyone this way.
     */
    function isOwnSeekTakenBack(playback) {
        if (ownSeek?.fromMs == null) return false;
        const since = playback.positionCapturedAtMs - ownSeek.at;
        if (since > BOUNCE_MS || Date.now() - ownSeek.at > OWN_SEEK_MEMORY_MS) return false;
        const expected = ownSeek.fromMs + (playback.isPlaying ? since : 0);
        return Math.abs(playback.positionMs - expected) <= TRACK_HOLD_TOLERANCE_MS;
    }

    // What is left once a song plays is corrected if it is more than this.
    const FINE_TOLERANCE_MS = 300;
    const FINE_SETTLE_MS = 250;
    const FINE_TRIES = 3;
    const FINE_TIMEOUT_MS = 3_000;

    /**
     * Line a playing song up with `target()`, in ms.
     *
     * Verified live (2026-12-30): TIDAL loads for 0.05-1 s after a start or
     * a seek, and was behind by that much for the rest of the song: within
     * the hold's tolerance and the runtime's.
     *
     * Ends when the user does something. Resolves to TIDAL's state before
     * that if they paused, else null (their seek: see `keepSuppressedSeek`).
     */
    async function lineUp(target) {
        const productIdOf = state => String(state?.playbackControls?.mediaProduct?.productId);
        const productId = productIdOf(store?.getState());
        const change = remoteChanges;
        let aimed = { positionMs: target(), at: Date.now() };
        let leadMs = 0;
        let playing = store?.getState();
        for (let tries = 0; ; tries += 1) {
            // Where the player is, once it moves. It updates its position
            // only every 0.1-0.3 s, so the reading furthest on is the best.
            let movedFrom = null;
            let ahead = -Infinity; // position minus time
            const deadline = Date.now() + FINE_TIMEOUT_MS;
            for (;;) {
                const state = store?.getState();
                if (!state || remoteChanges !== change || userSeek || productIdOf(state) !== productId) return null;
                if (!isPlaying(state.playbackControls)) return playing;
                playing = state;
                const now = Date.now();
                const position = actualPositionMs(state);
                const arrived = position >= aimed.positionMs - TRACK_HOLD_TOLERANCE_MS &&
                    position <= aimed.positionMs + (now - aimed.at) + TRACK_HOLD_TOLERANCE_MS;
                if (state.playbackControls.playbackState !== "PLAYING") {
                    movedFrom = null;
                    ahead = -Infinity;
                } else if (arrived) {
                    movedFrom ??= position;
                    ahead = Math.max(ahead, position - now);
                    if (position - movedFrom >= FINE_SETTLE_MS) break;
                } else if (movedFrom != null) {
                    return null; // the user's seek
                }
                if (now >= deadline) return null; // the runtime catches up
                await new Promise(resolve => setTimeout(resolve, TRACK_START_POLL_MS));
            }
            const behind = target() - (ahead + Date.now());
            if (Math.abs(behind) <= FINE_TOLERANCE_MS || tries >= FINE_TRIES) break;
            if (tries > 0) leadMs += behind;
            const wanted = Math.max(0, target() + leadMs);
            const seconds = Number(getMediaItem(store.getState(), productId)?.duration);
            if (seconds > 0 && wanted > seconds * 1000 - TRACK_HOLD_TOLERANCE_MS) break; // it is ending
            seek(wanted);
            setRemoteMutationWindow();
            aimed = { positionMs: wanted, at: Date.now() };
        }
        const state = store.getState();
        const position = actualPositionMs(state);
        if (Math.abs(position - livePositionMs(getPlayback(state))) > TRACK_HOLD_TOLERANCE_MS) {
            dispatch("playbackControls/TIME_UPDATE", position / 1000);
        }
        return null;
    }

    /** `lineUp` within a remote change: a pause meanwhile is the user's. */
    async function lineUpInChange(target) {
        const before = await lineUp(target);
        if (!before || !store) return;
        // Only the playback, as the queue may have changed on our side.
        takenOverFrom = { ...store.getState(), playbackControls: before.playbackControls };
    }

    /** Seek, and wait (at most 1.5 s) until TIDAL reports the new position. */
    async function seekAndWait(positionMs) {
        seek(positionMs);
        const at = Date.now();
        await waitFor(state => {
            const now = getPlayback(state);
            const target = positionMs + (now.isPlaying ? Date.now() - at : 0);
            return Math.abs(livePositionMs(now) - target) <= TRACK_HOLD_TOLERANCE_MS;
        }, 1_500);
        if (store && getPlayback(store.getState()).isPlaying) {
            await lineUpInChange(() => positionMs + Date.now() - at);
        }
    }

    async function playTrack(track) {
        const productId = await resolveTrack(track);
        dispatch("content/FETCH_AND_PLAY_MEDIA_ITEM", {
            itemId: String(productId),
            itemType: "track",
            sourceContext: SOURCE_CONTEXT,
        });
    }

    /**
     * Load `entries` (from `currentEntryId` on) into TIDAL's play queue.
     *
     * Resolves to `{ unavailableEntryIds }`: upcoming entries with no TIDAL
     * match are left out of TIDAL's queue and reported, the rest still plays.
     * If the *current* entry has no match, nothing is changed and a
     * `trackUnavailable` error is thrown.
     */
    async function replaceQueue(entries, currentEntryId, playback) {
        if (!Array.isArray(entries)) {
            throw new TypeError("Queue entries must be an array");
        }
        assertLocalPlayback();
        // The session keeps playing while songs are looked up and loaded.
        const calledAt = Date.now();

        if (entries.length === 0) {
            // Verified live: CLEAR_QUEUE empties the queue, unloads the
            // current track (media product null, IDLE) and stops the sound
            // within 0.3 s. It also resets shuffle and repeat, which are off
            // during a session anyway.
            setRemoteMutationWindow();
            if (store.getState()?.playbackControls?.mediaProduct ||
                (store.getState()?.playQueue?.elements ?? []).length) {
                dispatch("playQueue/CLEAR_QUEUE");
            }
            return { unavailableEntryIds: [] };
        }

        const selectedIndex = currentEntryId == null
            ? 0
            : entries.findIndex(entry => entry.entryId === currentEntryId);
        if (selectedIndex < 0) {
            throw new Error(`Current queue entry was not found: ${currentEntryId}`);
        }

        // Entries before currentEntryId are history, not upcoming queue items.
        const orderedEntries = entries.slice(selectedIndex);

        // The current entry first, before the user's queue is touched: if it
        // can't play, nothing changes and the rest isn't searched for. It
        // starts before the rest is looked up. Text searches run one at a
        // time here, and songs from other providers often carry no ISRC, so
        // a long playlist took seconds to look up while nothing played.
        const known = loadedProductIds();
        const [current] = await resolveEntries([orderedEntries[0]], known);
        if (current.error) {
            throw trackUnavailableError([current]);
        }
        // The player needs TIDAL's metadata for every element.
        if ((await ensureMediaItems([current.productId])).length) {
            throw trackUnavailableError([{
                entry: current.entry,
                error: new TrackLookupError(`TIDAL could not load track ${current.productId}`),
            }]);
        }

        // Look the rest up while the song starts: the hold below took 6 s
        // with TIDAL hidden (verified live), and the lookups don't touch
        // the queue.
        const lookups = resolveEntries(orderedEntries.slice(1), known);
        lookups.catch(() => {}); // awaited below; don't report it twice
        // Verified live (2026-12-10): after a start that failed ("No active
        // player"), TIDAL had a list of its own instead of the session's.
        const lost = state => !isCurrentElement(state, current);
        const load = async results => {
            writeQueue(results);
            if (!playback) return null;
            const target = await startLoadedTrack(current.productId, playback, calledAt, {
                lost,
                reload: () => writeQueue(results),
            });
            const state = store.getState();
            if (!lost(state) && playsAnother(state, current.productId)) {
                throw new Error("TIDAL's player stayed on another song");
            }
            return target;
        };
        // With the songs behind it that TIDAL has already. Verified live
        // (2026-12-30): a song that ended while the queue was only the
        // current one started TIDAL's radio (see `playsAnother`).
        const loadedAlready = orderedEntries.slice(1)
            .filter(entry => known.has(entry.entryId))
            .map(entry => ({ entry, productId: known.get(entry.entryId) }));
        const target = await load([current, ...loadedAlready]);
        const started = store.getState();
        // Beside the lookups; it doesn't touch the queue.
        const linedUp = target && !lost(started) ? lineUp(target) : null;
        linedUp?.catch(() => {}); // awaited below

        const upcoming = await lookups;
        const failures = upcoming.filter(result => result.error);
        const found = upcoming.filter(result => !result.error);
        const missing = new Set(await ensureMediaItems(found.map(result => result.productId)));
        const playable = found.filter(result => !missing.has(String(result.productId)));
        const unloadable = found.filter(result => missing.has(String(result.productId)));
        if (lost(started)) {
            // Not the user's doing (the song was still starting): again. More
            // than once, as TIDAL's radio can come back when the session has
            // no next song (repeat one on its last; verified live, 2026-12-30).
            let attempts = 0;
            do {
                await load([current, ...playable]);
                attempts += 1;
            } while (attempts < RELOAD_ATTEMPTS && lost(store.getState()));
            if (lost(store.getState())) throw new Error("TIDAL plays something else instead of the session's song");
        } else if (lost(store.getState())) {
            // The user started something during the lookups, or TIDAL's
            // autoplay did: `remoteChange` reports it.
            takenOverFrom = started;
        } else {
            appendUpcoming(current, playable);
            const before = await linedUp;
            if (before) takenOverFrom = { ...store.getState(), playbackControls: before.playbackControls };
        }

        return {
            unavailableEntryIds: [...failures, ...unloadable].map(failure => failure.entry.entryId),
        };
    }

    /**
     * The player has another song than `productId`, and isn't loading.
     *
     * Verified live (2026-12-30): the song before ended while the queue was
     * only the new one, so TIDAL's autoplay fetched its radio. The queue was
     * written again, but the radio's first song reached the player after
     * that: the queue had the session's song, the player the radio's, for as
     * long as nobody touched it (2 of 14 restarts in a song's last second).
     */
    function playsAnother(state, productId) {
        const controls = state?.playbackControls;
        const playing = controls?.mediaProduct?.productId;
        return playing != null && !controls.prefilled && String(playing) !== String(productId);
    }

    function isCurrentElement(state, result) {
        const queue = state?.playQueue;
        return String(queue?.elements?.[queue?.currentIndex]?.mediaItemId) === String(result.productId);
    }

    /**
     * Put `results` behind the current element. Verified live:
     * `CLEAR_UPCOMING` and `APPEND_ELEMENTS` don't reach the player, so the
     * song plays on.
     */
    function appendUpcoming(current, results) {
        const queue = store.getState().playQueue;
        const upcomingCount = (queue.elements?.length ?? 0) - queue.currentIndex - 1;
        if (upcomingCount === 0 && results.length === 0) return;
        setRemoteMutationWindow();
        if (upcomingCount > 0) dispatch("playQueue/CLEAR_UPCOMING");
        if (results.length) {
            dispatch("playQueue/APPEND_ELEMENTS", { elements: results.map(queueElement) });
        }
        saveQueue();
    }

    /**
     * Have TIDAL save the queue together with its songs' metadata, for its
     * next page load. Read in TIDAL's bundle (2.49) and seen live: `RESET`
     * and `APPEND_ELEMENTS` save nothing, and a skip saves the elements
     * without their metadata. After a reload TIDAL then dropped the whole
     * queue ("no metadata for this song"), showed no playback bar, and its
     * native player played the old song to its end. Adding no songs changes
     * nothing, but saves everything.
     */
    function saveQueue() {
        dispatch("playQueue/ADD_NOW_REST_OF_TRACK_LIST", { context: SOURCE_CONTEXT, mediaItemIds: [] });
    }

    // Read in TIDAL's reducer (not tested live): while casting (TIDAL
    // Connect, Chromecast, Sonos) the queue type is "cloud" and the queue
    // lives on the other device. TIDAL ignores most queue actions then, but
    // RESET would still overwrite the local copy. The cloud queue
    // ("cloudV2", behind a server flag that was off) keeps the queue on
    // TIDAL's servers and is untested.
    function assertLocalPlayback() {
        if (store.getState()?.playQueue?.type === "cloud") {
            throw new Error("TIDAL is playing on another device (TIDAL Connect or casting); Attune can only follow TIDAL playing on this computer");
        }
    }

    function queueElement(result) {
        return {
            context: SOURCE_CONTEXT,
            mediaItemId: String(result.productId),
            priority: "priority_none",
            uid: uidForEntry(result.entry.entryId),
        };
    }

    /**
     * Make `results` ({ entry, productId }, current first) TIDAL's whole
     * queue. This replaced `ADD_MEDIA_ITEMS_TO_QUEUE` with
     * `overwritePlayQueue`, which restarted the current song and started a
     * new one playing. Verified live (TIDAL 2.48):
     *
     * - **The current song stays** (TIDAL's current element is that track
     *   and the player has it): `CLEAR_UPCOMING` keeps only the current
     *   element, `APPEND_ELEMENTS` adds the rest. Neither reaches the
     *   player; the song played on without a gap.
     * - **Another song**: `RESET` sets all elements. The player saga then
     *   loads the current one *without playing it*, so a paused join is
     *   never heard; `startLoadedTrack` then seeks and plays.
     *   RESET doesn't keep a song that is already playing: TIDAL's "player
     *   has it" check reads `localStorage.playerState`, which TIDAL only
     *   writes when the window is hidden or shown. So it reloaded the song
     *   paused from 0 in most tries, which is why the case above exists.
     *
     * Either way we choose the uids, so every element carries its session
     * entry ID, which also survives a bridge reload.
     */
    function writeQueue(results) {
        const state = store.getState();
        const queue = state?.playQueue;
        const controls = state?.playbackControls;
        const firstId = String(results[0].productId);
        const currentElement = queue?.elements?.[queue?.currentIndex];
        const keepsTrack = currentElement != null &&
            String(currentElement.mediaItemId) === firstId &&
            String(controls?.mediaProduct?.productId) === firstId &&
            controls?.mediaProduct?.referenceId === currentElement.uid &&
            !controls?.prefilled;

        setRemoteMutationWindow();
        if (keepsTrack) {
            dispatch("playQueue/CLEAR_UPCOMING");
            if (results.length > 1) {
                dispatch("playQueue/APPEND_ELEMENTS", { elements: results.slice(1).map(queueElement) });
            }
            entryIdByQueueUid.set(String(currentElement.uid), results[0].entry.entryId);
        } else {
            // Verified live (2026-12-30, 7 of 16 restarts of a song at its
            // end): the player says 0 after this, then starts from here.
            jumpTargets = [...jumpTargets.slice(-19), actualPositionMs(store.getState())];
            dispatch("playQueue/RESET", { currentIndex: 0, elements: results.map(queueElement) });
        }
        saveQueue();
    }

    function livePositionMs(playback) {
        return playback.positionMs + (playback.isPlaying ? Math.max(0, Date.now() - playback.positionCapturedAtMs) : 0);
    }

    /**
     * Where the player really is, in ms: the SDK's own position if it was
     * found, else the store's.
     *
     * Verified live: a track loaded paused (RESET) is "prefetched", and
     * PLAY on it reloads it from the player's own position. A seek made
     * before the player had finished loading was undone by the load (to 0)
     * without the store hearing of it: the store said 12 s, the song then
     * started at 0. Only the player's position shows that.
     */
    function actualPositionMs(state) {
        if (getPlayerPosition) {
            try {
                const seconds = Number(getPlayerPosition());
                if (Number.isFinite(seconds)) return Math.round(seconds * 1000);
            } catch {
                // Fall back to the store.
            }
        }
        return livePositionMs(getPlayback(state));
    }

    /**
     * Bring a freshly loaded track to the session's position and play state,
     * and keep it there until it stays put.
     *
     * Verified live (TIDAL 2.48, after `playQueue/RESET`):
     * - The new track loads paused. `playbackControls.prefilled` is true from
     *   the RESET until the player has it (MEDIA_PRODUCT_TRANSITION, 40–200
     *   ms). A SEEK before that goes to the previous track and is lost; a
     *   PLAY waits for the load.
     * - Seeking a track that was loaded paused worked (15.000 s, then PLAY
     *   continued from there), but once a seek was undone about 230 ms later,
     *   when the player finished loading. So the hold re-applies until the
     *   state stayed put; while paused it waits longer, as there is nothing
     *   to hear meanwhile.
     * - The seek can leave `playbackState` at STALLED, which sets
     *   `desiredPlaybackState` back to PLAYING; the PAUSE dispatched after it
     *   wins (`isPlaying` then reads false).
     * Local changes aren't reported meanwhile: none of this is the user's
     * doing.
     *
     * `lost(state)`: the track is no longer TIDAL's current one; give up.
     * `reload()`: write the queue again when the player went elsewhere.
     * `playAsked`: TIDAL has its PLAY already; a second would start it over.
     *
     * Resolves to where the song should be, as a function, once it plays
     * there (to about a second: see `lineUp`), else to null.
     */
    async function startLoadedTrack(
        productId, playback, calledAt,
        { lost = () => false, reload = null, playAsked = false } = {},
    ) {
        // `positionMs` is valid at `positionCapturedAtMs` (local clock; the
        // runtime stamps snapshots so). Internal callers pass TIDAL's own
        // playback, whose sync point can be seconds old: anchoring those
        // at the call made a kept song jump back (verified live, 0.8 s).
        const capturedAt = Number(playback.positionCapturedAtMs);
        const anchor = Number.isFinite(capturedAt) && Math.abs(Date.now() - capturedAt) < MAX_SYNC_SKEW_MS
            ? capturedAt
            : calledAt;
        const target = () => (playback.positionMs ?? 0) + (playback.isPlaying ? Math.max(0, Date.now() - anchor) : 0);
        const wantPlaying = Boolean(playback.isPlaying);
        const loaded = state =>
            String(state?.playbackControls?.mediaProduct?.productId) === String(productId) &&
            !state?.playbackControls?.prefilled;
        // Verified live: a track loaded paused by RESET keeps the previous
        // track's `desiredPlaybackState: PLAYING`, so `isPlaying` reads true
        // although nothing plays. Playing counts only once the player says
        // so; a pause once it was asked for.
        const playStateHolds = state => wantPlaying
            ? state.playbackControls.playbackState === "PLAYING"
            : !isPlaying(state.playbackControls);
        // The player's own position and the store's can disagree either way
        // after a paused load (verified live: player 0 and store 12, and
        // player 12 and store 0). The session follows the store and PLAY
        // follows the player, so both have to be right.
        const near = value => Math.abs(value - target()) <= TRACK_HOLD_TOLERANCE_MS;
        const playerHolds = state => near(actualPositionMs(state));
        const storeHolds = state => near(livePositionMs(getPlayback(state)));
        // Verified live (2026-12-30): on a track that never started, TIDAL's
        // player keeps a seek until it plays. Until then it says 0, or where
        // TIDAL was paused in the track before (80 s, in a paused session just
        // joined). Asking again only piles up seeks (90 in 10 s). A seek
        // undone by the load looks the same, so ask twice, then leave it: it
        // is carried out when the track starts.
        let seeks = 0;
        let soughtAt = 0;
        let soughtFrom = null;
        const seekToTarget = () => {
            const from = store ? actualPositionMs(store.getState()) : null;
            seeks = from === soughtFrom ? seeks + 1 : 1;
            soughtFrom = from;
            soughtAt = Date.now();
            seek(target());
        };
        const isUnmoved = state => !wantPlaying && getPlayerPosition != null &&
            actualPositionMs(state) === soughtFrom;
        const seekWaits = state => seeks >= 2 && isUnmoved(state);
        const positionHolds = state => (playerHolds(state) || seekWaits(state)) && storeHolds(state);
        // The user's own seek while the track starts. Verified live
        // (2026-12-30): each seek in the first 0.5 s was undone. TIDAL jumps by
        // itself too, but only to where the track before was, to a seek that
        // waited in the player, or to 0 and on from there.
        const startedAt = Date.now();
        // Where TIDAL was already, by its player and by its store (they
        // differ while a seek loads), and where the player was at the PLAY:
        // it starts at 0, then goes there.
        const leftovers = store
            ? [actualPositionMs(store.getState()), livePositionMs(getPlayback(store.getState()))]
            : [];
        let hasPlayed = false;
        let jump = null;
        // Where TIDAL jumped to, or null. The player can report the old
        // position once more after a seek, so the store's counts as well.
        const jumpedTo = state => {
            if (!wantPlaying || !loaded(state)) return null;
            if (playStateHolds(state)) {
                hasPlayed = true;
                // Stalled after this it is buffering: no PLAY for a second.
                if (commandedAt != null) commandedAt = Date.now();
            }
            const position = actualPositionMs(state);
            const elapsed = Date.now() - startedAt;
            const byItself = at => near(at) || [0, ...leftovers, ...jumpTargets].some(from =>
                at >= from - TRACK_HOLD_TOLERANCE_MS && at <= from + elapsed + TRACK_HOLD_TOLERANCE_MS);
            if (!hasPlayed) return null;
            return [position, livePositionMs(getPlayback(state))].find(at => !byItself(at)) ?? null;
        };
        const userSought = state => {
            const position = jumpedTo(state);
            if (position == null) {
                jump = null;
                return false;
            }
            const now = Date.now();
            if (!jump || position < jump.position - TRACK_HOLD_TOLERANCE_MS ||
                position > jump.position + (now - jump.at) + TRACK_HOLD_TOLERANCE_MS) {
                jump = { position, at: now };
            }
            if (now - jump.at < USER_SEEK_STABLE_MS) return false;
            if (Math.abs(actualPositionMs(state) - position) > TRACK_HOLD_TOLERANCE_MS) seek(position);
            else if (Math.abs(livePositionMs(getPlayback(state)) - position) > TRACK_HOLD_TOLERANCE_MS) {
                dispatch("playbackControls/TIME_UPDATE", position / 1000);
            }
            return true;
        };
        let commandedAt = playAsked ? Date.now() : null;
        let reloadedAt = 0;

        await holdUntil({
            timeoutMs: TRACK_START_TIMEOUT_MS,
            stableMs: wantPlaying ? TRACK_HOLD_STABLE_MS : TRACK_HOLD_PAUSED_STABLE_MS,
            abandoned: state => {
                if (lost(state)) return true;
                if (!userSought(state)) return false;
                userSeek = { productId: String(productId) };
                return true;
            },
            matches: state => loaded(state) && playStateHolds(state) && positionHolds(state),
            correct(state) {
                if (jump) return false; // perhaps the user's
                if (!loaded(state)) {
                    if (reload && playsAnother(state, productId) && Date.now() - reloadedAt >= PLAY_STATE_RETRY_MS) {
                        reloadedAt = Date.now();
                        commandedAt = null;
                        reload();
                        return true;
                    }
                    // Loading: the next PLAY waits from the end of that.
                    if (commandedAt != null) commandedAt = Date.now();
                    return false; // a seek now would be lost
                }
                // First: seek, then play or pause (PLAY makes the player
                // load the track for real, keeping the position: 170 ms).
                if (commandedAt == null) {
                    if (!positionHolds(state)) seekToTarget();
                    leftovers.push(actualPositionMs(store.getState()));
                    setPlaying(wantPlaying);
                    commandedAt = Date.now();
                    return true;
                }
                if (!playStateHolds(state)) {
                    // A PLAY on a stopped player reloads the track, so
                    // don't repeat it while that's under way. Verified live
                    // (2026-12-30): 0.6-0.8 s to load, 0.55 s more until it
                    // plays. Repeated a second after the first, each PLAY
                    // stopped the start before it, for 4-10 s of silence.
                    const loads = !hasPlayed || state.playbackControls.playbackState === "STALLED";
                    const retryMs = wantPlaying && loads ? PLAY_START_RETRY_MS : PLAY_STATE_RETRY_MS;
                    if (Date.now() - commandedAt < retryMs) return false;
                    setPlaying(wantPlaying);
                    commandedAt = Date.now();
                    return true;
                }
                if (!playerHolds(state) && !seekWaits(state)) {
                    if (isUnmoved(state) && Date.now() - soughtAt < PAUSED_SEEK_RETRY_MS) return false;
                    seekToTarget();
                    return true;
                }
                if (!storeHolds(state)) {
                    // The player is right, or will be: only tell the store.
                    dispatch("playbackControls/TIME_UPDATE", target() / 1000);
                    return true;
                }
                return false;
            },
        });
        // If the player still isn't there, the store at least says where the
        // session is; `alignPlayerBeforePlay` puts the player there on PLAY.
        if (!wantPlaying && store && loaded(store.getState()) && !storeHolds(store.getState())) {
            dispatch("playbackControls/TIME_UPDATE", target() / 1000);
        }
        if (!store || !loaded(store.getState())) return null;
        // The position is Attune's from here on, not left over from the song
        // before. Verified live (2026-12-30): 3:25 right after a load read as 0.
        activeTrackStartedAt = null;
        if (hasPlayed) jumpTargets = [];
        loadedPaused = wantPlaying ? null : { productId: String(productId), positionMs: target() };
        return wantPlaying && !userSeek && isPlaying(store.getState().playbackControls) ? target : null;
    }

    // The song Attune loaded paused and that hasn't played since.
    let loadedPaused = null;
    const POSITION_CHECK_MS = 700;
    const POSITION_JUMP_MS = 2_000;
    const BOUNCE_MEMORY_MS = 5_000;
    let positionTimer = null;
    let storePosition = null; // as last seen, with its song and time
    let storeJump = null; // its last jump: from, to, at
    let lostSeek = null; // a jump taken back: to, at

    /**
     * Notice a seek that TIDAL's store shows and then takes back, although
     * the player carried it out.
     *
     * Verified live (2026-12-30, TIDAL without Attune): after 2 of 63 seeks a
     * last progress report from before the seek put the store back, and it
     * stayed there while the player went on from the new position. A store
     * that is merely ahead of the player is no such case: the player says the
     * old position for over a second when it seeks to a part it has to load.
     */
    function noteStorePosition(state) {
        const now = Date.now();
        const playback = getPlayback(state);
        const productId = String(state?.playbackControls?.mediaProduct?.productId);
        const seen = { productId, isPlaying: playback.isPlaying, positionMs: livePositionMs(playback), at: now };
        const last = storePosition;
        storePosition = seen;
        if (!last || last.productId !== productId) {
            storeJump = null;
            lostSeek = null;
            return;
        }
        const expected = last.positionMs + (last.isPlaying ? now - last.at : 0);
        if (Math.abs(seen.positionMs - expected) <= POSITION_JUMP_MS) return;
        const isBack = storeJump && now - storeJump.at < BOUNCE_MS &&
            Math.abs(seen.positionMs - storeJump.from) <= POSITION_JUMP_MS;
        lostSeek = isBack ? { to: storeJump.to, at: storeJump.at } : null;
        storeJump = { from: expected, to: seen.positionMs, at: now };
        clearTimeout(positionTimer);
        if (lostSeek && getPlayerPosition) positionTimer = setTimeout(restoreLostSeek, POSITION_CHECK_MS);
    }

    function restoreLostSeek() {
        const state = store?.getState();
        if (!lostSeek || !state) return;
        const sinceSeek = Date.now() - lostSeek.at;
        const position = actualPositionMs(state);
        const isThere = position >= lostSeek.to - TRACK_HOLD_TOLERANCE_MS &&
            position <= lostSeek.to + sinceSeek + TRACK_HOLD_TOLERANCE_MS;
        if (isThere && state.playbackControls.playbackState === "PLAYING") {
            lostSeek = null;
            // The corrected store shows the seek like any other.
            if (Math.abs(position - livePositionMs(getPlayback(state))) > TRACK_HOLD_TOLERANCE_MS) {
                dispatch("playbackControls/TIME_UPDATE", position / 1000);
            }
        } else if (sinceSeek < BOUNCE_MEMORY_MS) {
            positionTimer = setTimeout(restoreLostSeek, POSITION_CHECK_MS);
        }
    }

    // Where TIDAL may jump by itself when it next plays, in ms: seeks the
    // player still keeps (see `startLoadedTrack`; it carries them out on the
    // next song too), and where it was before a load.
    let jumpTargets = [];
    // A seek of the user's that ended a hold, not shared yet.
    let userSeek = null;

    function shareUserSeek() {
        if (!userSeek || applying > 0) return;
        const { productId } = userSeek;
        userSeek = null;
        const state = store?.getState();
        if (String(state?.playbackControls?.mediaProduct?.productId) !== productId) return;
        const { currentEntryId } = getState();
        if (currentEntryId == null) return;
        sendOperation({
            type: "playback.seek",
            entryId: currentEntryId,
            positionMs: Math.round(livePositionMs(getPlayback(state))),
        });
    }

    // Holds running (see `holdUntil`); they notice the user's seeks themselves.
    let holds = 0;

    /**
     * Keep a seek of the user's that falls into the time in which local
     * changes aren't shared: while a session change is still being applied,
     * or just after it. Verified live (2026-12-30): 20 ms after a song's
     * start was settled, a seek was dropped, and undone 3 s later.
     */
    function keepSuppressedSeek(beforeReduxState, afterReduxState) {
        // Paused by the session in between, it isn't compared further on.
        const settling = Date.now() < suppressLocalChangesUntil ||
            (sessionPause && getPlayback(beforeReduxState).isPlaying && !getPlayback(afterReduxState).isPlaying);
        if (holds > 0 || !(applying > 0 || settling) || !beforeReduxState || !afterReduxState) return;
        if (trackReferenceOf(beforeReduxState) !== trackReferenceOf(afterReduxState)) return;
        let before;
        let after;
        try {
            before = stateFromRedux(beforeReduxState);
            after = stateFromRedux(afterReduxState);
        } catch {
            return;
        }
        if (after.playback.positionMs <= TRACK_START_POSITION_MS) return;
        if (!(after.playback.isPlaying ? positionWasSought(before, after) : wasSoughtInPause(after.playback))) return;
        if (after.playback.isPlaying) noteUserSeek(before.playback);
        else sessionPause.sought = true;
        userSeek = { productId: String(afterReduxState.playbackControls.mediaProduct?.productId) };
        // Otherwise shared once the change is applied.
        if (applying === 0) setTimeout(shareUserSeek, REMOTE_CHANGE_SUPPRESSION_MS);
    }

    const SESSION_PAUSE_MEMORY_MS = 3_000;
    // The runtime moves TIDAL right after a pause.
    const OUTDATED_POSITION_MS = 1_000;
    // The user's last seek while playing: when, and the playback before it.
    let latestUserSeek = null;
    // The session's last pause: where TIDAL was then, and whether the user
    // sought around it.
    let sessionPause = null;

    /**
     * Pause for the session, without losing a seek the user just made.
     *
     * Verified live (2026-12-30): of real clicks on TIDAL's bar from 0.2 s
     * before the pause came to 0.3 s after it, all were lost. The store goes
     * back to its last sync point on PAUSE, so the runtime then always moves
     * TIDAL to where the session paused, and that undid the seek.
     */
    function pauseForSession() {
        const state = store.getState();
        keepSuppressedSeek(previousStoreState, state);
        previousStoreState = state;
        const soughtBefore = latestUserSeek && Date.now() - latestUserSeek.at < OUTDATED_POSITION_MS;
        sessionPause = {
            at: Date.now(),
            productId: String(state?.playbackControls?.mediaProduct?.productId),
            // Without the user's seek: the session may not know it yet.
            positionMs: livePositionMs(soughtBefore ? latestUserSeek.from : getPlayback(state)),
            syncedAt: state?.playbackControls?.latestCurrentTimeSyncTimestamp,
            sought: Boolean(soughtBefore),
        };
        setPlaying(false);
    }

    function noteUserSeek(from) {
        latestUserSeek = { at: Date.now(), from };
    }

    /**
     * Whether the runtime moves TIDAL to where the session paused, not
     * knowing the user's seek yet. Once per pause: others may seek too.
     */
    function isOutdatedPausePosition(positionMs) {
        // The seek may have come since the pause was applied.
        keepSuppressedSeek(previousStoreState, store.getState());
        if (!sessionPause?.sought || Date.now() - sessionPause.at > OUTDATED_POSITION_MS) return false;
        if (Math.abs(positionMs - sessionPause.positionMs) > 1_200) return false;
        sessionPause.sought = false;
        sessionPause.at = -Infinity;
        return true;
    }

    /** Whether the user sought since the session's pause. */
    function wasSoughtInPause(playback) {
        const pause = sessionPause;
        const controls = store?.getState()?.playbackControls;
        return Boolean(pause) && !pause.sought && Date.now() - pause.at < SESSION_PAUSE_MEMORY_MS &&
            String(controls?.mediaProduct?.productId) === pause.productId &&
            // Else it is still from before the pause.
            controls.latestCurrentTimeSyncTimestamp !== pause.syncedAt &&
            !isOwnSeek(playback) && !isOwnSeekTakenBack(playback) &&
            Math.abs(playback.positionMs - pause.positionMs) > 1_200;
    }

    // Counts the session's changes, to notice a new one.
    let remoteChanges = 0;

    /**
     * Play pressed in TIDAL on a song Attune loaded paused: start it where
     * the session is.
     *
     * Verified live (2026-12-30): TIDAL plays such a song from the player's
     * position, which is 0 until it has played. Its store goes to 0 half a
     * second after the press, with or without a seek waiting in the player.
     */
    function noteLocalStart(state) {
        if (!loadedPaused) return;
        const { productId } = loadedPaused;
        if (String(state?.playbackControls?.mediaProduct?.productId) !== productId) {
            jumpTargets.push(loadedPaused.positionMs);
            loadedPaused = null;
            return;
        }
        const playback = getPlayback(state);
        if (!playback.isPlaying) {
            loadedPaused.positionMs = playback.positionMs;
            return;
        }
        const { positionMs } = loadedPaused;
        loadedPaused = null;
        if (applying > 0) return; // the session's own start
        sendOperation({ type: "playback.setPlaying", isPlaying: true });
        startWhereLoaded(productId, positionMs, state).catch(error => {
            sendEvent("Error", `Could not start at the session's position: ${error.message}`);
        });
    }

    async function startWhereLoaded(productId, positionMs, pressed) {
        const change = remoteChanges;
        const now = Date.now();
        const stopped = state =>
            String(state?.playbackControls?.mediaProduct?.productId) !== productId || !isPlaying(state.playbackControls);
        const target = await startLoadedTrack(
            productId,
            { isPlaying: true, positionMs, positionCapturedAtMs: now },
            now,
            { playAsked: true, lost: state => remoteChanges !== change || stopped(state) },
        );
        if (!store || remoteChanges !== change) return;
        const state = store.getState();
        rebaseLocalChanges();
        if (!stopped(state)) {
            shareUserSeek();
            if (target) await lineUp(target);
            return;
        }
        userSeek = null;
        // Paused or skipped meanwhile: that is the user's, so share it.
        previousStoreState = pressed;
        suppressLocalChangesUntil = 0;
        scheduleEmit(state);
    }

    /**
     * Keep correcting TIDAL toward a target until it has matched for
     * `stableMs`, or `timeoutMs` passes. Its store states don't reliably say
     * when an action has taken effect (a loading track can still undo a pause,
     * a reload restores and resumes by itself), so instead of waiting for one
     * signal, re-apply whenever it differs. Local changes aren't reported
     * meanwhile: none of this is the user's doing.
     */
    //
    // Checked on every store change, plus a timer for the stable period and
    // retries (see `backgroundTimers`). `correct`
    // returns whether it dispatched anything; only then is the next
    // correction held back by TRACK_HOLD_RETRY_MS.
    function holdUntil({ timeoutMs, stableMs, matches, correct, abandoned = () => false }) {
        suppressLocalChangesUntil = Date.now() + timeoutMs + REMOTE_CHANGE_SUPPRESSION_MS;
        const deadline = Date.now() + timeoutMs;
        holds += 1;
        return new Promise((resolve, reject) => {
            let matchingSince = null;
            let lastCorrected = 0;
            let timer = null;
            let done = false;
            let scheduled = false;
            let unsubscribe = () => {};

            const finish = (error, value) => {
                if (done) return;
                done = true;
                holds -= 1;
                clearTimeout(timer);
                unsubscribe();
                setRemoteMutationWindow();
                if (error) reject(error);
                else resolve(value);
            };
            const check = () => {
                scheduled = false;
                if (done) return;
                if (!store) return finish(null, false);
                const now = Date.now();
                if (now >= deadline) return finish(null, false);
                const state = store.getState();
                if (abandoned(state)) return finish(null, false);
                if (matches(state)) {
                    matchingSince ??= now;
                    if (now - matchingSince >= stableMs) return finish(null, true);
                } else {
                    matchingSince = null;
                    if (now - lastCorrected >= TRACK_HOLD_RETRY_MS) {
                        try {
                            if (correct(state)) lastCorrected = Date.now();
                        } catch (error) {
                            return finish(error);
                        }
                    }
                }
                clearTimeout(timer);
                const wait = matchingSince != null
                    ? stableMs - (Date.now() - matchingSince)
                    : TRACK_HOLD_RETRY_MS - (Date.now() - lastCorrected);
                timer = setTimeout(check, Math.max(TRACK_START_POLL_MS, Math.min(wait, deadline - Date.now())));
            };
            // Not inside TIDAL's dispatch: our corrections dispatch too.
            const schedule = () => {
                if (scheduled || done) return;
                scheduled = true;
                Promise.resolve().then(check);
            };
            unsubscribe = store.subscribe(schedule);
            check();
        });
    }

    // ---------------------------------------------------------------------
    // Neutral state
    // ---------------------------------------------------------------------

    // TIDAL's queue order and play state as one comparable value.
    function restoreKey(state) {
        const elements = state?.playQueue?.elements ?? [];
        return JSON.stringify([
            elements.map(element => element?.mediaItemId),
            state?.playbackControls?.mediaProduct?.productId ?? null,
            isPlaying(state?.playbackControls ?? {}),
        ]);
    }

    /**
     * After attaching (which reloads TIDAL), wait for TIDAL to finish
     * restoring itself, then play on if the reload interrupted the music
     * (see `silenceReload`), or else pause and keep it paused.
     *
     * Verified live: after the reload TIDAL reports an empty queue, restores
     * its queue, then resumes playback by itself. All of that looks like the
     * user's doing, so nothing is reported until this is done.
     */
    async function settle({ pause = true } = {}) {
        suppressLocalChangesUntil = Date.now() + SETTLE_TIMEOUT_MS + REMOTE_CHANGE_SUPPRESSION_MS;
        const deadline = Date.now() + SETTLE_TIMEOUT_MS;
        let previous = null;
        let unchangedSince = Date.now();
        while (Date.now() < deadline) {
            const state = store.getState();
            const key = restoreKey(state);
            if (key !== previous) {
                previous = key;
                unchangedSince = Date.now();
            }
            // An empty queue may be all there is, but give a restore longer.
            const empty = (state?.playQueue?.elements ?? []).length === 0;
            if (Date.now() - unchangedSince >= (empty ? SETTLE_EMPTY_MS : SETTLE_STABLE_MS)) break;
            await new Promise(resolve => setTimeout(resolve, TRACK_START_POLL_MS));
        }
        const resume = resumeAfterRestore && store.getState()?.playbackControls?.mediaProduct != null;
        resumeAfterRestore = false;
        if (resume) {
            await applyOperation({ type: "playback.setPlaying", isPlaying: true });
        } else if (pause) {
            await holdUntil({
                timeoutMs: TRACK_START_TIMEOUT_MS,
                stableMs: SETTLE_PAUSED_MS,
                matches: state => !isPlaying(state?.playbackControls ?? {}),
                correct: () => {
                    setPlaying(false);
                    return true;
                },
            });
        } else {
            setRemoteMutationWindow();
        }
    }

    /**
     * Turn off what a session can't follow: shuffle and repeat (they change
     * what plays next behind Attune's back). Returns the user's settings,
     * for `restoreAfterSession`. Shuffle is turned off without reordering
     * the queue (TIDAL's own button also unshuffles it). Autoplay is only
     * read: its songs are caught when they start (`isOwnAutoplay`).
     */
    function prepareForSession() {
        const state = store.getState();
        const previous = {
            shuffle: Boolean(state?.playQueue?.shuffleModeEnabled),
            repeatMode: Number.isInteger(state?.playQueue?.repeatMode) ? state.playQueue.repeatMode : REPEAT_OFF,
            autoPlay: typeof state?.settings?.autoPlay === "boolean" ? state.settings.autoPlay : null,
        };
        setRemoteMutationWindow();
        if (previous.shuffle) dispatch("playQueue/DISABLE_SHUFFLE_MODE");
        if (previous.repeatMode !== REPEAT_OFF) dispatch("playQueue/SET_REPEAT_MODE", REPEAT_OFF);
        reportedAutoplay = previous.autoPlay;
        keepNeutral = true;
        return previous;
    }

    /**
     * The user switched autoplay in Attune: the same as TIDAL's own switch.
     * The change is reported back like any other (`Autoplay`).
     */
    function setAutoplay(enabled) {
        dispatch("settings/SET_AUTOPLAY", enabled === true);
    }

    /** Put back the settings `prepareForSession` returned. */
    function restoreAfterSession(previous) {
        keepNeutral = false;
        if (!previous || typeof previous !== "object") return;
        setRemoteMutationWindow();
        if (previous.shuffle === true) dispatch("playQueue/ENABLE_SHUFFLE_MODE");
        if (Number.isInteger(previous.repeatMode) && previous.repeatMode !== REPEAT_OFF) {
            dispatch("playQueue/SET_REPEAT_MODE", previous.repeatMode);
        }
    }

    async function applyState(nextState) {
        if (!nextState || !Array.isArray(nextState.queue) || !nextState.playback) {
            throw new TypeError("Invalid Attune music state");
        }

        setRemoteMutationWindow();
        return replaceQueue(
            nextState.queue,
            nextState.currentEntryId ?? nextState.queue[0]?.entryId ?? null,
            nextState.playback,
        );
    }

    // The playback is re-stamped as of now, so callers can overwrite
    // `positionMs` with a position meant as "now".
    function cloneState(state) {
        return {
            queue: state.queue.map(entry => ({
                entryId: entry.entryId,
                track: { ...entry.track, artists: [...entry.track.artists] },
            })),
            currentEntryId: state.currentEntryId,
            playback: {
                ...state.playback,
                positionMs: livePositionMs(state.playback),
                positionCapturedAtMs: Date.now(),
            },
        };
    }

    function moveArrayItem(items, fromIndex, toIndex) {
        if (fromIndex < 0 || fromIndex >= items.length || toIndex < 0 || toIndex >= items.length) {
            throw new RangeError("Queue index is out of range");
        }
        const [item] = items.splice(fromIndex, 1);
        items.splice(toIndex, 0, item);
    }

    /**
     * Look entries up without changing the queue, so that loading them
     * later is quick (the lookups and TIDAL's metadata are cached). Not a remote change: it runs
     * beside them, which lets the session load the current song and a few
     * after it at once and the rest when this is done. Resolves to
     * `{ unavailableEntryIds }`.
     */
    async function prefetch(entries) {
        if (!Array.isArray(entries)) throw new TypeError("Queue entries must be an array");
        const results = await resolveEntries(entries, loadedProductIds());
        const found = results.filter(result => !result.error);
        const missing = new Set(await ensureMediaItems(found.map(result => result.productId)));
        return {
            unavailableEntryIds: results
                .filter(result => result.error || missing.has(String(result.productId)))
                .map(result => result.entry.entryId),
        };
    }

    async function applyOperation(operation) {
        if (!operation || typeof operation.type !== "string") {
            throw new TypeError("Invalid Attune operation");
        }

        setRemoteMutationWindow();

        switch (operation.type) {
            case "queue.replace": {
                const currentState = getState();
                const currentEntryId = operation.currentEntryId ?? operation.entries[0]?.entryId ?? null;
                const playback = cloneState(currentState).playback;
                if (currentEntryId !== currentState.currentEntryId) {
                    // Protocol 2: where the new current song is (a list may
                    // be resumed part-way); without it, from 0, playing.
                    playback.positionMs = operation.playback?.positionMs ?? 0;
                    playback.isPlaying = operation.playback ? Boolean(operation.playback.isPlaying) : true;
                    playback.positionCapturedAtMs = Date.now();
                }
                return replaceQueue(operation.entries, currentEntryId, playback);
            }

            case "queue.insert": {
                const incremental = await insertUpcoming(operation.entry, operation.index);
                if (incremental) return incremental;
                const state = cloneState(getState());
                const index = Math.max(0, Math.min(operation.index, state.queue.length));
                state.queue.splice(index, 0, {
                    entryId: operation.entry.entryId,
                    track: { ...operation.entry.track, artists: [...operation.entry.track.artists] },
                });
                if (!state.currentEntryId || index === 0) {
                    state.currentEntryId = operation.entry.entryId;
                    state.playback.positionMs = 0;
                }
                return replaceQueue(state.queue, state.currentEntryId, state.playback);
            }

            case "queue.remove": {
                const incremental = removeUpcoming(operation.entryId);
                if (incremental) return incremental;
                const state = cloneState(getState());
                const index = state.queue.findIndex(entry => entry.entryId === operation.entryId);
                if (index < 0) throw new Error(`Queue entry not found: ${operation.entryId}`);
                state.queue.splice(index, 1);
                if (state.currentEntryId === operation.entryId) {
                    state.currentEntryId = state.queue[0]?.entryId ?? null;
                    state.playback.positionMs = 0;
                }
                return replaceQueue(state.queue, state.currentEntryId, state.playback);
            }

            case "queue.move": {
                const incremental = moveUpcoming(operation.entryId, operation.toIndex);
                if (incremental) return incremental;
                const state = cloneState(getState());
                const fromIndex = state.queue.findIndex(entry => entry.entryId === operation.entryId);
                if (fromIndex < 0) throw new Error(`Queue entry not found: ${operation.entryId}`);
                if (state.currentEntryId === operation.entryId && operation.toIndex !== 0) {
                    throw new Error("Moving the currently playing entry behind upcoming tracks is not supported");
                }
                moveArrayItem(state.queue, fromIndex, operation.toIndex);
                if (operation.toIndex === 0) {
                    state.currentEntryId = operation.entryId;
                    state.playback.positionMs = 0;
                }
                return replaceQueue(state.queue, state.currentEntryId, state.playback);
            }

            case "playback.select":
            case "playback.advance": {
                const targetId = operation.entryId ?? operation.targetEntryId;
                const state = cloneState(getState());
                if (!state.queue.some(entry => entry.entryId === targetId)) {
                    throw new Error(`Playback target is not in the queue: ${targetId}`);
                }
                const targetIndex = state.queue.findIndex(entry => entry.entryId === targetId);
                state.queue = state.queue.slice(targetIndex);
                state.currentEntryId = targetId;
                state.playback.positionMs = operation.positionMs ?? 0;
                state.playback.isPlaying = operation.isPlaying ?? true;
                return replaceQueue(state.queue, targetId, state.playback);
            }

            case "playback.seek": {
                const state = getState();
                if (operation.entryId !== state.currentEntryId) {
                    throw new Error("Cannot seek a track that is not currently playing");
                }
                if (isOutdatedPausePosition(operation.positionMs)) return { unavailableEntryIds: [] };
                await seekAndWait(operation.positionMs);
                return { unavailableEntryIds: [] };
            }

            case "playback.setPlaying": {
                const state = store.getState();
                const productId = state?.playbackControls?.mediaProduct?.productId;
                const paused = !getPlayback(state).isPlaying;
                if (operation.isPlaying && paused && productId != null) {
                    // Resuming can reload the track (see alignPlayerBeforePlay),
                    // so hold it at the position like a freshly loaded one.
                    const positionMs = getPlayback(state).positionMs;
                    alignPlayerBeforePlay();
                    const now = Date.now();
                    const target = await startLoadedTrack(
                        productId,
                        { isPlaying: true, positionMs, positionCapturedAtMs: now },
                        now,
                    );
                    if (target) await lineUpInChange(target);
                } else if (!operation.isPlaying && !paused) {
                    pauseForSession();
                } else {
                    setPlaying(Boolean(operation.isPlaying));
                }
                return { unavailableEntryIds: [] };
            }

            default:
                throw new Error(`Unsupported Attune operation: ${operation.type}`);
        }
    }

    // ---------------------------------------------------------------------
    // Local state observation and operation emission
    // ---------------------------------------------------------------------

    /**
     * The queue edit that turns `before` into `after` (same current entry)
     * as operations, or null when it is no small edit. As in spotify.js.
     */
    function queueEditOperations(before, after) {
        const beforeIds = before.map(entry => entry.entryId);
        const afterIds = after.map(entry => entry.entryId);
        const same = (left, right) => left.length === right.length && left.every((id, index) => id === right[index]);
        if (same(beforeIds, afterIds)) return [];

        const added = after.filter(entry => !beforeIds.includes(entry.entryId));
        const removed = beforeIds.filter(id => !afterIds.includes(id));

        // Entries added (anywhere), nothing else changed.
        if (removed.length === 0 && added.length > 0 && added.length <= 20 &&
            same(beforeIds, afterIds.filter(id => beforeIds.includes(id)))) {
            return added.map(entry => ({
                type: "queue.insert",
                entry,
                index: afterIds.indexOf(entry.entryId),
            }));
        }
        // Entries removed, nothing else changed.
        if (added.length === 0 && removed.length > 0 && removed.length <= 20 &&
            same(afterIds, beforeIds.filter(id => afterIds.includes(id)))) {
            return removed.map(entryId => ({ type: "queue.remove", entryId }));
        }
        // One entry moved.
        if (added.length === 0 && removed.length === 0) {
            const first = beforeIds.findIndex((id, index) => id !== afterIds[index]);
            for (const moved of [beforeIds[first], afterIds[first]]) {
                if (same(beforeIds.filter(id => id !== moved), afterIds.filter(id => id !== moved))) {
                    return [{ type: "queue.move", entryId: moved, toIndex: afterIds.indexOf(moved) }];
                }
            }
        }
        return null;
    }

    // When a track starts, TIDAL resets its position sync point to 0 a moment
    // after the track was requested (verified live). That looks like a seek
    // back to the start; ignore such jumps shortly after a track change.
    const TRACK_START_GRACE_MS = 10_000;
    const TRACK_START_POSITION_MS = 1_500;
    // A sync point this much older than the track's start is the previous track's.
    const STALE_SYNC_MARGIN_MS = 50;
    // A sync point taken this soon after the track started is checked
    // against how long it has been playing.
    const TRACK_START_SYNC_WINDOW_MS = 1_000;
    let activeTrackReference = null;
    let activeTrackChangedAt = 0;
    // When the active track was seen to start, or null if it was already
    // there when the adapter first looked (its start is unknown).
    let activeTrackStartedAt = null;
    let activeTrackSeen = false;

    function trackReferenceOf(reduxState) {
        const product = reduxState?.playbackControls?.mediaProduct;
        return product ? String(product.referenceId ?? product.productId) : null;
    }

    function noteActiveTrack(reduxState) {
        const reference = trackReferenceOf(reduxState);
        if (reference !== activeTrackReference) {
            activeTrackReference = reference;
            activeTrackChangedAt = Date.now();
            activeTrackStartedAt = activeTrackSeen ? activeTrackChangedAt : null;
        }
        activeTrackSeen = true;
    }

    /**
     * The playback of `reduxState`, with a sync point from before the active
     * track started read as that track's start.
     *
     * Verified live (2026-11-13): skipping in TIDAL shows the new track for
     * about 220 ms with the previous track's sync point (75.6 s, from the
     * click), before TIDAL resets it to 0. The 180 ms debounce fell inside
     * that, so the skip was published as an advance to 75 s into the new
     * song: Attune's progress bar went on from where the old song was
     * skipped (or stuck at the end), and the others were sent there too.
     * TIDAL's reset afterwards was ignored as a track-start reset.
     */
    function playbackOf(reduxState) {
        const playback = getPlayback(reduxState);
        if (activeTrackStartedAt != null &&
            trackReferenceOf(reduxState) === activeTrackReference &&
            isPreviousTracksSyncPoint(playback)) {
            return { ...playback, positionMs: 0, positionCapturedAtMs: activeTrackStartedAt };
        }
        return playback;
    }

    /**
     * Whether a sync point belongs to the track before the active one.
     *
     * Usually it is simply older than the track's start. But a track TIDAL
     * still has loaded shows at the click itself (verified live,
     * 2026-11-15: after a repeat-one restart reloaded the song before it,
     * skipping to it again switched within 5 ms of the click and carried
     * the old song's 21.8 s), so the times can't tell them apart. A sync
     * point taken around the start that is further in than the track has
     * been playing is the old song's too.
     */
    function isPreviousTracksSyncPoint(playback) {
        const sinceStart = playback.positionCapturedAtMs - activeTrackStartedAt;
        if (sinceStart < -STALE_SYNC_MARGIN_MS) return true;
        return sinceStart < TRACK_START_SYNC_WINDOW_MS &&
            playback.positionMs > Math.max(0, sinceStart) + TRACK_START_POSITION_MS;
    }

    function positionWasSought(before, after) {
        // Without a current song (e.g. after CLEAR_QUEUE TIDAL still writes
        // the old position, verified live) there is nothing to seek.
        if (after.currentEntryId == null) return false;
        if (before.currentEntryId !== after.currentEntryId) return false;
        if (isOwnSeek(after.playback) || isOwnSeekTakenBack(after.playback)) return false;
        if (before.playback.isPlaying !== after.playback.isPlaying) return false;
        if (after.playback.positionMs <= TRACK_START_POSITION_MS &&
            Date.now() - activeTrackChangedAt < TRACK_START_GRACE_MS) {
            return false;
        }

        const actualDelta = after.playback.positionMs - before.playback.positionMs;
        const elapsed = after.playback.positionCapturedAtMs - before.playback.positionCapturedAtMs;
        const expectedDelta = before.playback.isPlaying ? Math.max(0, elapsed) : 0;
        return Math.abs(actualDelta - expectedDelta) > 1_200;
    }

    /**
     * A playlist or album the user starts replaces the session's queue.
     * Verified live (2026-12-31): TIDAL keeps songs added one at a time
     * ("priority_keep", as `insertUpcoming`'s are) right behind the new
     * list's first song. They are taken out before the list is shared. A song
     * played on its own has nothing else behind it, and they stay. Returns
     * whether any were removed.
     */
    function removeKeptForList(before, after) {
        if (!keepNeutral || !after.currentEntryId) return false;
        const old = new Set(before.queue.map(entry => entry.entryId));
        // Still there after Previous, which isn't a new list.
        if (old.has(after.currentEntryId) ||
            after.queue.some(entry => entry.entryId === before.currentEntryId)) return false;
        const kept = after.queue.filter(entry => old.has(entry.entryId));
        if (!kept.length || kept.length === after.queue.length - 1) return false;
        for (const entry of kept) removeUpcoming(entry.entryId);
        const left = new Set(getState().queue.map(entry => entry.entryId));
        return kept.some(entry => !left.has(entry.entryId));
    }

    function emitLocalChanges(beforeReduxState, afterReduxState) {
        if (applying > 0 || Date.now() < suppressLocalChangesUntil) return;
        // What the session sees of TIDAL is its queue and playback; the store
        // replaces each when it changes. Most store changes are elsewhere
        // (views, search, the library), and reading both queues for them
        // found nothing.
        if (beforeReduxState?.playQueue === afterReduxState?.playQueue &&
            beforeReduxState?.playbackControls === afterReduxState?.playbackControls) {
            return;
        }

        let before;
        let after;
        try {
            before = stateFromRedux(beforeReduxState);
            after = stateFromRedux(afterReduxState);
        } catch (error) {
            sendEvent("Error", `Could not read TIDAL state: ${error.message}`);
            return;
        }

        if (isOwnAutoplay(before, after, afterReduxState?.settings?.autoPlay === true)) {
            // TIDAL played its radio of the last song (`mix/PLAY_MIX`, which
            // replaces the queue). Not the session's: pause it, and let the
            // runtime put the session's song back.
            setRemoteMutationWindow();
            setPlaying(false);
            sendEvent("OwnAutoplay");
            return;
        }

        if (removeKeptForList(before, after)) {
            // Compare again without them; removing them brings an update.
            previousStoreState = beforeReduxState;
            return;
        }

        const currentChanged = before.currentEntryId !== after.currentEntryId;
        // Small edits as small operations, as the other adapters do. A
        // replace of the whole queue for every edit in TIDAL (seen live,
        // 2026-11-18: one removal sent all 78 songs) is refused as stale
        // when someone else changed the queue meanwhile, which undid the
        // TIDAL user's edit.
        let edits = null;
        if (currentChanged && after.currentEntryId && before.queue[1]?.entryId === after.currentEntryId) {
            // Moved on to the next entry, perhaps with an edit besides.
            edits = queueEditOperations(before.queue.slice(1), after.queue);
            if (edits) {
                sendOperation({
                    type: "playback.advance",
                    targetEntryId: after.currentEntryId,
                    positionMs: after.playback.positionMs,
                    isPlaying: after.playback.isPlaying,
                });
                edits.forEach(sendOperation);
            }
        } else if (!currentChanged) {
            edits = queueEditOperations(before.queue, after.queue);
            edits?.forEach(sendOperation);
        }
        if (edits === null) {
            sendOperation({
                type: "queue.replace",
                entries: after.queue,
                currentEntryId: after.currentEntryId,
            });
        }

        if (before.playback.isPlaying !== after.playback.isPlaying) {
            sendOperation({
                type: "playback.setPlaying",
                isPlaying: after.playback.isPlaying,
            });
        }

        if (positionWasSought(before, after)) {
            noteUserSeek(before.playback);
            sendOperation({
                type: "playback.seek",
                entryId: after.currentEntryId,
                positionMs: after.playback.positionMs,
            });
        }

        // Preserve the original event for the current in-app diagnostics/UI.
        if (currentChanged ||
            before.playback.isPlaying !== after.playback.isPlaying ||
            positionWasSought(before, after)) {
            sendEvent("PlaystateChange", getPlayState());
        }
    }

    function subscribeToStore() {
        previousStoreState = store.getState();
        let controls = null;
        storeUnsubscribe = store.subscribe(() => {
            const nextState = store.getState();
            if (nextState?.playbackControls !== controls) {
                controls = nextState?.playbackControls;
                noteStorePosition(nextState);
            }
            if (!nextState?.view?.appReady) return;

            // On every change, before debouncing or suppression, so remote
            // track changes count too.
            noteActiveTrack(nextState);
            noteLocalStart(nextState);
            scheduleEmit(nextState);
        });
    }

    function scheduleEmit(nextState) {
        pendingStoreState = nextState;
        clearTimeout(storeEventTimer);
        storeEventTimer = setTimeout(() => {
            const before = previousStoreState;
            const after = pendingStoreState;
            previousStoreState = after;
            pendingStoreState = null;
            storeEventTimer = null;
            keepSuppressedSeek(before, after);
            if (before && after) emitLocalChanges(before, after);
            if (after) keepShuffleAndRepeatOff(after);
        }, STORE_EVENT_DEBOUNCE_MS);
    }

    // Set while a session runs: TIDAL's own shuffle and repeat stay off.
    let keepNeutral = false;
    // TIDAL's autoplay setting as last reported to the runtime.
    let reportedAutoplay = null;

    /**
     * The user pressed repeat or shuffle in TIDAL during a session.
     *
     * Repeat belongs to the session: report the press (the runtime turns
     * the session's repeat on or off) and switch TIDAL's off again.
     *
     * TIDAL's shuffle button reorders the queue in the same action, so the
     * new order has just been shared like any other queue change. Only the
     * flag is switched off again (that keeps the order), so TIDAL doesn't
     * shuffle what the session writes later.
     */
    function keepShuffleAndRepeatOff(reduxState) {
        if (!keepNeutral) return;
        // Autoplay is the user's: Attune only reports it.
        const autoPlay = reduxState?.settings?.autoPlay;
        if (typeof autoPlay === "boolean" && autoPlay !== reportedAutoplay) {
            reportedAutoplay = autoPlay;
            sendEvent("Autoplay", { enabled: autoPlay });
        }
        if (applying > 0 || Date.now() < suppressLocalChangesUntil) return;
        const queue = reduxState?.playQueue;
        const repeatOn = Number.isInteger(queue?.repeatMode) && queue.repeatMode !== REPEAT_OFF;
        const shuffleOn = Boolean(queue?.shuffleModeEnabled);
        if (!repeatOn && !shuffleOn) return;
        if (repeatOn) sendOperation({ type: "playback.setRepeat", mode: "one" });
        setRemoteMutationWindow();
        if (repeatOn) dispatch("playQueue/SET_REPEAT_MODE", REPEAT_OFF);
        if (shuffleOn) dispatch("playQueue/DISABLE_SHUFFLE_MODE");
    }

    /**
     * During a session, the app's own autoplay starting a song after the
     * session's last one: that song had (nearly) ended, autoplay is on, and
     * a song the session doesn't have is current. TIDAL then plays the last
     * song's radio (read in its saga `playbackEnded`).
     */
    function isOwnAutoplay(before, after, autoplayOn) {
        if (!keepNeutral || !autoplayOn || before.queue.length !== 1 || !after.currentEntryId) return false;
        if (before.queue.some(entry => entry.entryId === after.currentEntryId)) return false;
        const duration = before.queue[0].track?.durationMs;
        if (!Number.isFinite(duration)) return false;
        const { positionMs, isPlaying, positionCapturedAtMs } = before.playback;
        const position = positionMs + (isPlaying ? Math.max(0, Date.now() - positionCapturedAtMs) : 0);
        return position >= duration - OWN_AUTOPLAY_SLACK_MS;
    }

    // ---------------------------------------------------------------------
    // Autoplay: what TIDAL would play after a song
    // ---------------------------------------------------------------------
    //
    // At the end of its queue, with autoplay on, TIDAL plays the last
    // song's track radio from its second song: the first is the song itself
    // (read in TIDAL's saga, verified live 2026-12-05). The open API's
    // `tracks/{id}/relationships/radio` names the radio's mix (255 ms), and
    // `mix/LOAD_TRACK_LIST_FOR_MIX_ID` loads its songs (99) into
    // `content.trackLists["mixes/<id>"]` and `content.mediaItems` (510 ms).
    // Loading a list changes neither the queue nor playback.

    const RECOMMEND_TIMEOUT_MS = 10_000;
    const MAX_RECOMMENDATIONS = 20;

    function mixItemIds(mixId, state = store.getState()) {
        const items = state?.content?.trackLists?.[`mixes/${mixId}`]?.sorted?.defaultSort?.items;
        return Array.isArray(items) && items.length > 0 ? items : null;
    }

    async function recommend(entry) {
        const radio = openApi?.endpoints?.getTracksByIdRelationshipsRadio;
        if (typeof radio?.initiate !== "function") return [];
        const seed = String(await resolveTrack(entry.track));
        const result = await store.dispatch(radio.initiate({ id: seed }, { subscribe: false }));
        if (result?.error) {
            throw new Error(`TIDAL has no radio for this song: ${JSON.stringify(result.error).slice(0, 200)}`);
        }
        const mixId = result?.data?.data?.[0]?.id;
        if (!mixId) return [];
        if (!mixItemIds(mixId)) {
            dispatch("mix/LOAD_TRACK_LIST_FOR_MIX_ID", { mixId });
            await waitFor(state => mixItemIds(mixId, state) != null, RECOMMEND_TIMEOUT_MS);
        }
        const state = store.getState();
        const tracks = [];
        for (const id of mixItemIds(mixId, state) ?? []) {
            if (String(id) === seed) continue;
            const item = getMediaItem(state, id);
            if (!item || item.allowStreaming === false || item.streamReady === false) continue;
            try {
                tracks.push({ ...toTrackDescriptor(item, id), provider: "Tidal", providerTrackId: String(id) });
            } catch {
                continue; // no metadata for it
            }
            if (tracks.length >= MAX_RECOMMENDATIONS) break;
        }
        return tracks;
    }

    // ---------------------------------------------------------------------
    // Legacy methods retained for the current Rust/UI call sites
    // ---------------------------------------------------------------------

    function getPlayState() {
        const state = store.getState();
        const productId = state.playbackControls?.mediaProduct?.productId;
        const track = productId != null ? getTrackDescriptor(productId, state) : null;
        const playback = getPlayback(state);
        const cover = productId != null ? getMediaItem(state, productId)?.album?.cover : null;

        return {
            track: track ? {
                ...track,
                provider: "Tidal",
                provider_track_id: String(productId),
                cover_url: coverUrlOf(cover, 320),
            } : null,
            position_ms: playback.positionMs,
            timestamp_ms: playback.positionCapturedAtMs,
            playing: playback.isPlaying,
        };
    }

    async function addToQueue(tracks) {
        const mediaItemIds = await Promise.all(tracks.map(resolveTrack));
        setRemoteMutationWindow();
        dispatch("playQueue/ADD_MEDIA_ITEMS_TO_QUEUE", {
            mediaItemIds,
            position: "last",
            sourceContext: SOURCE_CONTEXT,
        });
    }

    // ---------------------------------------------------------------------
    // Lifecycle and public bridge API
    // ---------------------------------------------------------------------

    function sendEvent(type, data) {
        if (typeof window[EVENT_BINDING] !== "function") {
            console.warn("[Attune] CDP event binding is unavailable", type);
            return;
        }

        const event = { type };
        if (data !== undefined) event.data = data;
        window[EVENT_BINDING](JSON.stringify(event));
    }

    function sendOperation(operation) {
        sendEvent("Operation", operation);
    }

    async function initialise() {
        await waitForStore();
        subscribeToStore();
        bridge.ready = true;
        sendEvent("Ready");
        console.info("[Attune] TIDAL adapter ready");
    }

    async function dispose() {
        keepNeutral = false;
        if (storeEventTimer) clearTimeout(storeEventTimer);
        clearTimeout(positionTimer);
        storeEventTimer = null;
        storeUnsubscribe?.();
        storeUnsubscribe = null;
        resourceObserver.disconnect();
        store = null;
        openApi = null;
        getPlayerPosition = null;
        loadedPaused = null;
        userSeek = null;
        jumpTargets = [];
        storePosition = null;
        lostSeek = null;
        previousStoreState = null;
        pendingStoreState = null;
        entryIdByQueueUid.clear();
        trackCache.clear();
        resolvedTrackCache.clear();
        sessionTracks.clear();
        isrcCandidates.clear();
        bridge.ready = false;
        stopTimers();

        if (window[BRIDGE_KEY] === bridge) delete window[BRIDGE_KEY];
        if (window.bridge === bridge) delete window.bridge;
    }

    // Methods that change TIDAL on the session's behalf.
    function remoteChange(apply) {
        return async (...args) => {
            applying += 1;
            remoteChanges += 1;
            try {
                return await apply(...args);
            } finally {
                applying -= 1;
                rebaseLocalChanges();
                if (takenOverFrom && store) {
                    previousStoreState = takenOverFrom;
                    suppressLocalChangesUntil = 0;
                    scheduleEmit(store.getState());
                }
                takenOverFrom = null;
                shareUserSeek();
            }
        };
    }

    const bridge = {
        version: BRIDGE_VERSION,
        ready: false,
        initialise,
        dispose,
        sendEvent,
        getState,
        getSnapshot: getState,
        applySnapshot: remoteChange(applyState),
        applyOperation: remoteChange(applyOperation),
        prefetch,
        settle: remoteChange(settle),
        prepareForSession: remoteChange(prepareForSession),
        restoreAfterSession: remoteChange(restoreAfterSession),
        interruption: () => null,
        recommend,
        setAutoplay,

        // Existing controller commands. Keeping these avoids breaking the
        // current Tauri UI while the session commands are integrated.
        getPlayState,
        playTrack,
        pause: async () => setPlaying(false),
        resume: async () => setPlaying(true),
        // A seek from Attune's own controls is published like the user's.
        seek: async positionMs => seek(positionMs, { own: false }),
        next: async () => dispatch("playbackControls/SKIP_NEXT"),
        previous: async () => dispatch("playQueue/MOVE_PREVIOUS"),
        addToQueue,
        moveQueueItem: async (fromIndex, toIndex) => {
            const state = cloneState(getState());
            const entry = state.queue[fromIndex];
            if (!entry) throw new RangeError("Queue index is out of range");
            await applyOperation({ type: "queue.move", entryId: entry.entryId, toIndex });
        },
        removeFromQueue: async index => {
            const state = getState();
            const entry = state.queue[index];
            if (!entry) throw new RangeError("Queue index is out of range");
            await applyOperation({ type: "queue.remove", entryId: entry.entryId });
        },
    };

    window[BRIDGE_KEY] = bridge;
    window.bridge = bridge;

    try {
        await initialise();
    } catch (error) {
        console.error("[Attune] TIDAL adapter initialization failed", error);
        sendEvent("Error", error?.message ?? String(error));
    }

    return bridge;
})();

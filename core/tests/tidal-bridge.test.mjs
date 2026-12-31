import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import test from "node:test";

const adapterPath = new URL("../src/adapters/tidal.js", import.meta.url);
const matcherPath = new URL("../src/adapters/matcher.js", import.meta.url);
const STORE_EVENT_SETTLE_MS = 250; // > the adapter's 180ms debounce
// Loading a queue: the first track loads this long, then starts playing.
const TRACK_LOAD_MS = 60;

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

// Tracks TIDAL knows but hasn't loaded into `content.mediaItems` yet: found
// by ISRC through the open API, loaded with LOAD_SINGLE_MEDIA_ITEM. Text
// search never finds them, so a match proves the ISRC path.
const CATALOG = {
    "404": {
        title: "Fourth Track (feat. Guest)",
        artists: [{ name: "Artist Four" }, { name: "Guest" }],
        album: { title: "Fourth Album" },
        duration: 210,
        isrc: "ISRC-FOURTH",
        streamReady: true,
    },
};

function createStore() {
    let state = {
        view: { appReady: true },
        content: {
            mediaItems: {
                "101": {
                    title: "Current Track",
                    artists: [{ name: "Artist One" }],
                    album: { title: "Current Album" },
                    duration: 180,
                    isrc: "ISRC-CURRENT",
                },
                "202": {
                    title: "Repeated Track",
                    artists: [{ name: "Artist Two" }],
                    album: { title: "Second Album" },
                    duration: 200,
                    isrc: "ISRC-REPEAT",
                    streamReady: true,
                },
                "303": {
                    title: "Third Track",
                    artists: [{ name: "Artist Three" }],
                    album: { title: "Third Album" },
                    duration: 150,
                },
            },
            trackLists: {},
        },
        settings: { autoPlay: true },
        playQueue: {
            type: "local",
            shuffleModeEnabled: false,
            repeatMode: 0,
            currentIndex: 1,
            elements: [
                { uid: "history", mediaItemId: "999" },
                { uid: "current", mediaItemId: "101" },
                { uid: "upcoming-a", mediaItemId: "202" },
                { uid: "upcoming-b", mediaItemId: "202" },
            ],
        },
        playbackControls: {
            mediaProduct: { productId: "101", referenceId: "current" },
            playbackState: "PLAYING",
            latestCurrentTime: 12.5,
            latestCurrentTimeSyncTimestamp: 123,
        },
    };

    const listeners = new Set();
    let generatedUid = 0;
    let pendingSearch = null;
    let pendingStart = null;
    let loadTimers = [];
    let playRequested = false;
    const searches = [];
    const isrcRequests = [];
    // What TIDAL keeps for its next page load.
    const saved = { elements: [], mediaItems: {} };
    // Tracks the player loaded (a reload restarts a song).
    const loads = [];

    function notify() {
        for (const listener of [...listeners]) listener();
    }

    function update(change) {
        state = structuredClone(state);
        change(state);
        notify();
    }

    // Position extrapolated from TIDAL's sync point, in seconds.
    function livePosition(controls) {
        const elapsed = controls.playbackState === "PLAYING"
            ? Math.max(0, Date.now() - controls.latestCurrentTimeSyncTimestamp) / 1000
            : 0;
        return controls.latestCurrentTime + elapsed;
    }

    // TIDAL's player SDK: its own position, which the store doesn't always
    // hear about.
    const sdk = {
        activePlayer: {
            position: 0, // seconds
            prefetched: false,
            // Set by a test: a seek on a track that never started waits for
            // it to play (verified live, 2026-12-30).
            seeksWaitForStart: false,
            waitingSeeks: [],
            // ... and TIDAL may start the track over without it.
            losesWaitingSeeks: false,
            // Set by a test: TIDAL shows the song at once and loads nothing.
            hasItAlready: false,
            // ... with the player still where it was paused before.
            keepsPositionMs: 0,
            // ... though it says 0 until it plays.
            saysZeroMeanwhile: false,
            // Set by a test: where the player is while the store is elsewhere.
            ahead: null,
            getPosition() {
                const controls = state.playbackControls;
                if (this.ahead) return this.ahead.from + (Date.now() - this.ahead.at) / 1000;
                return controls.playbackState === "PLAYING" ? livePosition(controls) : this.position;
            },
        },
    };
    const player = sdk.activePlayer;

    // Like the real player saga after playQueue/RESET (verified live): load
    // the current element paused ("prefetched"); announce it once loaded;
    // then the player finishes loading and puts its position back to 0,
    // undoing a seek made in between, without the store hearing of it.
    function loadCurrentPaused(productId, referenceId) {
        loadTimers.forEach(clearTimeout);
        loads.push(productId);
        playRequested = false;
        player.position = player.saysZeroMeanwhile ? 0 : player.keepsPositionMs / 1000;
        player.prefetched = true;
        state.playbackControls.mediaProduct = { productId, referenceId };
        if (player.hasItAlready) {
            Object.assign(state.playbackControls, { prefilled: false, playbackState: "NOT_PLAYING", latestCurrentTime: 0 });
            return;
        }
        state.playbackControls.prefilled = true;
        loadTimers = [
            setTimeout(() => update(s => {
                const c = s.playbackControls;
                c.prefilled = false;
                c.latestCurrentTime = 0;
                c.latestCurrentTimeSyncTimestamp = Date.now();
                c.playbackState = "NOT_PLAYING";
                if (playRequested) startPrefetched(c);
            }), TRACK_LOAD_MS),
            setTimeout(() => {
                if (state.playbackControls.playbackState !== "PLAYING") player.position = 0;
            }, TRACK_LOAD_MS * 2),
        ];
    }

    // PLAY on a prefetched track reloads it from the player's own position.
    function startPrefetched(controls) {
        player.prefetched = false;
        const waited = player.waitingSeeks.splice(0).at(-1);
        if (waited != null && !player.losesWaitingSeeks) player.position = waited;
        controls.latestCurrentTime = player.position;
        controls.latestCurrentTimeSyncTimestamp = Date.now();
        controls.playbackState = "PLAYING";
        if (!player.keepsPositionMs) return;
        // Briefly at 0, then where the player was before.
        controls.latestCurrentTime = 0;
        setTimeout(() => update(s => {
            s.playbackControls.latestCurrentTime = player.keepsPositionMs / 1000;
            s.playbackControls.latestCurrentTimeSyncTimestamp = Date.now();
        }), TRACK_LOAD_MS);
    }

    // TIDAL's open API client (RTK Query): `initiate` returns a thunk.
    const openApi = {
        reducerPath: "tidalOpenPlatformApi",
        endpoints: {
            getTracksByIdRelationshipsRadio: {
                initiate: args => async () => ({
                    data: { data: [{ id: `mix-of-${args.id}`, type: "playlists" }] },
                }),
            },
            getTracks: {
                initiate: args => async () => {
                    const isrcs = args.filter?.isrc ?? [];
                    isrcRequests.push([...isrcs]);
                    await sleep(5);
                    if (isrcs.length > 20) {
                        return { error: { status: 400, data: { errors: [{ code: "INVALID_ARRAY_LENGTH" }] } } };
                    }
                    const known = { ...state.content.mediaItems, ...CATALOG };
                    // ISRCs are compared without separators ("US-AB1-…").
                    const plain = value => value.replace(/-/g, "");
                    const hits = Object.entries(known).filter(([, item]) => item.isrc && isrcs.includes(plain(item.isrc)));
                    return {
                        data: {
                            data: hits.map(([id, item]) => ({
                                id,
                                type: "tracks",
                                attributes: {
                                    title: item.title,
                                    isrc: item.isrc,
                                    duration: `PT${Math.floor(item.duration / 60)}M${item.duration % 60}S`,
                                    availability: ["STREAM", "DJ"],
                                },
                                relationships: {
                                    artists: { data: item.artists.map((_, index) => ({ id: `${id}-artist-${index}`, type: "artists" })) },
                                    albums: { data: [{ id: `${id}-album`, type: "albums" }] },
                                },
                            })),
                            included: hits.flatMap(([id, item]) => [
                                ...item.artists.map((artist, index) => ({ id: `${id}-artist-${index}`, type: "artists", attributes: { name: artist.name } })),
                                { id: `${id}-album`, type: "albums", attributes: { title: item.album.title } },
                            ]),
                        },
                    };
                },
            },
        },
    };

    const store = {
        saved,
        searches,
        isrcRequests,
        loads,
        openApi,
        sdk,
        getState: () => state,
        subscribe(listener) {
            listeners.add(listener);
            return () => listeners.delete(listener);
        },
        dispatch(action) {
            if (typeof action === "function") return action(store.dispatch, store.getState);
            const { type, payload } = action;
            // Like Redux, never mutate the previous state object: the adapter
            // keeps it to compare before/after.
            state = structuredClone(state);

            if (type === "search/SEARCH_FOR") {
                // A query naming a known track returns it; "ghost" queries finish
                // with no results (like real TIDAL); anything else returns
                // "Current Track", which then fails the title match.
                // Like real TIDAL, results arrive asynchronously and a new
                // search cancels one still in flight.
                searches.push(payload.query);
                clearTimeout(pendingSearch);
                const query = payload.query.toLowerCase();
                const id = query.includes("repeated track") ? "202" : query.includes("third track") ? "303" : "101";
                const items = query.includes("ghost") ? [] : [id];
                const queryKey = `search/tracks/${encodeURIComponent(payload.query)}`;
                pendingSearch = setTimeout(() => update(s => {
                    s.content.trackLists[queryKey] = { sorted: { defaultSort: { items, loading: false } } };
                }), 10);
            } else if (type === "playQueue/ADD_MEDIA_ITEMS_TO_QUEUE") {
                state.playQueue = {
                    type: "local",
                    currentIndex: 0,
                    elements: payload.mediaItemIds.map(id => ({
                        uid: `new-${++generatedUid}`,
                        mediaItemId: String(id),
                    })),
                };
                state.playbackControls.mediaProduct = payload.mediaItemIds.length
                    ? { productId: String(payload.mediaItemIds[0]) }
                    : null;
                state.playbackControls.latestCurrentTime = 0;
                // Like TIDAL (verified live): the previous track's PLAYING
                // lingers for a moment, then the new track loads, then starts
                // playing from 0, undoing a pause or seek made before that.
                state.playbackControls.desiredPlaybackState = "PLAYING";
                clearTimeout(pendingStart);
                setTimeout(() => update(s => {
                    s.playbackControls.playbackState = "STALLED";
                }), TRACK_LOAD_MS / 3);
                pendingStart = setTimeout(() => update(s => {
                    s.playbackControls.playbackState = "PLAYING";
                    s.playbackControls.latestCurrentTime = 0;
                    s.playbackControls.latestCurrentTimeSyncTimestamp = Date.now();
                }), TRACK_LOAD_MS);
            } else if (type === "playQueue/RESET") {
                // Even the song already playing is loaded again, paused
                // (TIDAL's "player has it" check reads a value saved only
                // when the window is hidden; verified live).
                state.playQueue.elements = payload.elements;
                state.playQueue.currentIndex = payload.currentIndex ?? state.playQueue.currentIndex;
                const current = payload.elements[state.playQueue.currentIndex];
                if (current) loadCurrentPaused(String(current.mediaItemId), current.uid);
            } else if (type === "playQueue/MOVE_NEXT") {
                state.playQueue.currentIndex += 1;
            } else if (type === "playQueue/CLEAR_UPCOMING") {
                const queue = state.playQueue;
                queue.elements = queue.elements.slice(queue.currentIndex, queue.currentIndex + 1);
                queue.currentIndex = 0;
            } else if (type === "playQueue/APPEND_ELEMENTS") {
                state.playQueue.elements.push(...payload.elements);
            } else if (type === "playQueue/CLEAR_QUEUE") {
                loadTimers.forEach(clearTimeout);
                Object.assign(state.playQueue, { elements: [], currentIndex: 0, repeatMode: 0, shuffleModeEnabled: false });
                Object.assign(state.playbackControls, {
                    mediaProduct: null,
                    playbackState: "IDLE",
                    desiredPlaybackState: "NOT_PLAYING",
                    latestCurrentTime: 0,
                    latestCurrentTimeSyncTimestamp: Date.now(),
                });
            } else if (type === "playbackControls/TIME_UPDATE") {
                state.playbackControls.latestCurrentTime = payload;
                state.playbackControls.latestCurrentTimeSyncTimestamp = Date.now();
            } else if (type === "mix/LOAD_TRACK_LIST_FOR_MIX_ID") {
                // A song's radio starts with the song itself (verified live).
                const seed = payload.mixId.replace("mix-of-", "");
                const items = [seed, ...["202", "303"].filter(id => id !== seed)];
                setTimeout(() => update(s => {
                    s.content.trackLists[`mixes/${payload.mixId}`] = { sorted: { defaultSort: { items } } };
                }), 10);
            } else if (type === "content/LOAD_SINGLE_MEDIA_ITEM") {
                const item = CATALOG[payload.id];
                if (item) setTimeout(() => update(s => { s.content.mediaItems[payload.id] = item; }), 10);
            } else if (type === "playQueue/ADD_AT_INDEX") {
                state.playQueue.elements.splice(payload.index, 0, ...payload.mediaItemIds.map(id => ({
                    uid: `new-${++generatedUid}`,
                    mediaItemId: String(id),
                })));
            } else if (type === "playQueue/REMOVE_ELEMENT") {
                const queue = state.playQueue;
                const index = queue.elements.findIndex(element => element.uid === payload.uid);
                if (index >= 0 && index !== queue.currentIndex) {
                    queue.elements.splice(index, 1);
                    if (index < queue.currentIndex) queue.currentIndex -= 1;
                }
            } else if (type === "playQueue/MOVE_TRACK") {
                // Like TIDAL: insert at toIndex, then remove the original;
                // the moved element gets a new uid.
                const elements = state.playQueue.elements;
                const from = payload.fromIndex;
                const to = Math.min(payload.toIndex, elements.length);
                elements.splice(to, 0, { ...elements[from], uid: `moved-${++generatedUid}` });
                elements.splice(from < to ? from : from + 1, 1);
            } else if (type === "playQueue/DISABLE_SHUFFLE_MODE") {
                state.playQueue.shuffleModeEnabled = false;
            } else if (type === "playQueue/ENABLE_SHUFFLE_MODE") {
                state.playQueue.shuffleModeEnabled = true;
            } else if (type === "playQueue/ENABLE_SHUFFLE_MODE_AND_SHUFFLE_ITEMS") {
                // TIDAL's own button: the flag, and what comes next reordered.
                state.playQueue.shuffleModeEnabled = true;
                const { elements, currentIndex } = state.playQueue;
                const upcoming = elements.slice(currentIndex + 1).reverse();
                elements.splice(currentIndex + 1, upcoming.length, ...upcoming);
            } else if (type === "playQueue/SET_REPEAT_MODE") {
                state.playQueue.repeatMode = payload;
            } else if (type === "settings/SET_AUTOPLAY") {
                state.settings.autoPlay = payload;
            } else if (type === "test/SET_QUEUE") {
                state.playQueue.elements = payload.elements;
                state.playQueue.currentIndex = 0;
                state.playbackControls.mediaProduct = payload.elements.length
                    ? { productId: payload.elements[0].mediaItemId }
                    : null;
            } else if (type === "test/USER_NEXT") {
                // The user pressed next. Verified live: the new track shows
                // for about 220 ms with the previous track's sync point,
                // written at the click about 740 ms before, then TIDAL
                // resets it to 0.
                // A track TIDAL still has loaded shows at the click itself
                // (`payload.showsAfterMs: 0`, verified live).
                const controls = state.playbackControls;
                const showsAfterMs = payload?.showsAfterMs ?? 740;
                const clickedAt = Date.now() - showsAfterMs;
                controls.latestCurrentTime = livePosition(controls) - showsAfterMs / 1000;
                controls.latestCurrentTimeSyncTimestamp = clickedAt;
                state.playQueue.currentIndex += 1;
                const next = state.playQueue.elements[state.playQueue.currentIndex];
                controls.mediaProduct = { productId: next.mediaItemId, referenceId: next.uid };
                setTimeout(() => update(s => {
                    s.playbackControls.latestCurrentTime = 0;
                    s.playbackControls.latestCurrentTimeSyncTimestamp = Date.now();
                }), 220);
            } else if (type === "test/SET_PLAYBACK") {
                Object.assign(state.playbackControls, payload);
            } else if (type === "playbackControls/SEEK") {
                // Before the player has the new track a seek is lost.
                if (!state.playbackControls.prefilled) {
                    if (player.seeksWaitForStart && player.prefetched) player.waitingSeeks.push(payload);
                    else player.position = payload;
                    state.playbackControls.latestCurrentTime = payload;
                    state.playbackControls.latestCurrentTimeSyncTimestamp = Date.now();
                }
            } else if (type === "playbackControls/PAUSE") {
                const controls = state.playbackControls;
                if (controls.playbackState === "PLAYING") player.position = livePosition(controls);
                controls.latestCurrentTime = livePosition(controls);
                controls.latestCurrentTimeSyncTimestamp = Date.now();
                controls.desiredPlaybackState = "NOT_PLAYING";
                if (!controls.prefilled) controls.playbackState = "NOT_PLAYING";
                playRequested = false;
            } else if (type === "playbackControls/PLAY") {
                const controls = state.playbackControls;
                controls.desiredPlaybackState = "PLAYING";
                // A play during the load waits for it.
                if (controls.prefilled) {
                    playRequested = true;
                } else if (player.prefetched) {
                    startPrefetched(controls);
                } else if (controls.playbackState !== "PLAYING") {
                    controls.playbackState = "PLAYING";
                    controls.latestCurrentTimeSyncTimestamp = Date.now();
                }
            }

            // TIDAL's save (read in its bundle, 2.49): the elements after
            // these, with their metadata only after the ones that add songs.
            const savesAll = ["ADD_AT_INDEX", "ADD_NOW_REST_OF_TRACK_LIST", "CLEAR_UPCOMING"]
                .some(name => type === `playQueue/${name}`);
            if (savesAll || ["MOVE_NEXT", "MOVE_TRACK", "REMOVE_ELEMENT"].some(name => type === `playQueue/${name}`)) {
                saved.elements = structuredClone(state.playQueue.elements);
                if (savesAll) {
                    saved.mediaItems = Object.fromEntries(saved.elements
                        .map(({ mediaItemId }) => [mediaItemId, state.content.mediaItems[mediaItemId]]));
                }
            }

            notify();
        },
    };
    return store;
}

async function loadAdapter({ store = createStore(), withOpenApi = true, localStorage, nativePlayer, globals = {} } = {}) {
    const events = [];
    const context = { observerDisconnected: false };
    let randomId = 0;

    // The renderer script dynamically imports TIDAL chunks. Replace only that
    // import site so this test can supply a deterministic mock store accessor.
    // The shared matcher goes ahead, as Attune injects it.
    const original = `${await readFile(matcherPath, "utf8")}\n;\n${await readFile(adapterPath, "utf8")}`;
    const source = original.replace("await import(url)", "await loadModule(url)");
    assert.notEqual(source, original, "test import hook was not applied");

    function getGlobalStore() {
        if (!store) throw new Error("No global store set");
        return store;
    }
    // Same shape as the SDK's export, which the adapter finds by its code.
    const sdk = store.sdk;
    function getPosition() { return sdk.activePlayer?.getPosition() ?? 0; }

    const vmContext = vm.createContext({
        window: nativePlayer ? { NativePlayerComponent: { Player: () => nativePlayer } } : {},
        document: { querySelectorAll: () => [] },
        performance: {
            now: () => Date.now(),
            getEntriesByType: () => [{ name: "mock://tidal/renderer.js" }],
        },
        PerformanceObserver: class {
            observe() {}
            disconnect() { context.observerDisconnected = true; }
        },
        crypto: { randomUUID: () => `generated-${++randomId}` },
        loadModule: async () => withOpenApi
            ? { getGlobalStore, getPosition, openApi: store.openApi }
            : { getGlobalStore, getPosition },
        ...(localStorage ? { localStorage } : {}),
        structuredClone,
        setTimeout,
        clearTimeout,
        console: { info() {}, log() {}, warn() {}, error() {} },
        ...globals,
    });
    vmContext.window.__jamEvent = payload => events.push(JSON.parse(payload));

    const script = new vm.Script(source, { filename: fileURLToPath(adapterPath) });
    const bridge = await script.runInContext(vmContext);
    return { bridge, store, events, context, window: vmContext.window };
}

const repeatedTrack = {
    title: "Repeated Track",
    artists: ["Artist Two"],
    isrc: "ISRC-REPEAT",
    album: "Second Album",
    durationMs: 200_000,
};
const ghostTrack = { title: "Ghost Song", artists: ["Nobody"] };
const thirdTrack = { title: "Third Track", artists: ["Artist Three"], album: "Third Album", durationMs: 150_000 };

function playback(isPlaying = true, positionMs = 0) {
    return { isPlaying, positionMs, positionCapturedAtMs: Date.now() };
}

const entryIds = state => Array.from(state.queue, entry => entry.entryId);
const operations = events => events.filter(event => event.type === "Operation");

test("TIDAL adapter exposes the shared API and normalizes queue history/duplicates", async () => {
    const { bridge, events, context, window } = await loadAdapter();

    assert.equal(bridge.version, 1);
    assert.equal(bridge.ready, true);
    assert.ok(events.some(event => event.type === "Ready"));

    const initialState = bridge.getState();
    assert.equal(initialState.queue.length, 3, "played history should be excluded");
    assert.equal(initialState.queue[0].track.title, "Current Track");
    assert.notEqual(
        initialState.queue[1].entryId,
        initialState.queue[2].entryId,
        "duplicate tracks must keep distinct queue-entry identities",
    );

    const outcome = await bridge.applySnapshot({
        queue: [
            { entryId: "session-current", track: repeatedTrack },
            { entryId: "session-copy", track: repeatedTrack },
        ],
        currentEntryId: "session-current",
        playback: playback(false, 5_000),
    });
    assert.deepEqual([...outcome.unavailableEntryIds], []);

    const appliedState = bridge.getState();
    assert.deepEqual(entryIds(appliedState), ["session-current", "session-copy"]);
    assert.equal(appliedState.playback.positionMs, 5_000);
    assert.equal(appliedState.playback.isPlaying, false);

    const playOutcome = await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
    assert.deepEqual([...playOutcome.unavailableEntryIds], []);
    assert.equal(bridge.getState().playback.isPlaying, true);

    await bridge.dispose();
    assert.equal(bridge.ready, false);
    assert.equal(context.observerDisconnected, true);
    assert.equal(window.__ATTUNE_BRIDGE_V1__, undefined);
    assert.equal(window.bridge, undefined);
});

function memoryStorage(entries) {
    const items = new Map(Object.entries(entries));
    return {
        get length() { return items.size; },
        key: index => [...items.keys()][index] ?? null,
        getItem: key => items.get(key) ?? null,
        setItem: (key, value) => items.set(key, String(value)),
        items,
    };
}

test("TIDAL is kept from resuming by itself after the attach reload", async () => {
    const saved = { currentlyPlaying: true, mediaId: "101", mediaTimestamp: 42.5, mediaType: "track", setTime: 1 };
    const storage = memoryStorage({
        "_TIDAL_123playerState": JSON.stringify(saved),
        "_TIDAL_456playerState": JSON.stringify({ ...saved, currentlyPlaying: false }),
        unrelated: JSON.stringify({ currentlyPlaying: true }),
    });
    await loadAdapter({ localStorage: storage });
    assert.deepEqual(JSON.parse(storage.items.get("_TIDAL_123playerState")), { ...saved, currentlyPlaying: false });
    assert.equal(JSON.parse(storage.items.get("_TIDAL_456playerState")).currentlyPlaying, false);
    assert.equal(JSON.parse(storage.items.get("unrelated")).currentlyPlaying, true);
});

test("TIDAL's player is silenced before the reloaded page starts, and plays on once settled", async () => {
    const saved = { currentlyPlaying: true, mediaId: "101", mediaTimestamp: 42.5, mediaType: "track" };
    for (const [age, resumes] of [[50, true], [60_000, false]]) {
        const store = createStore();
        store.dispatch({ type: "playbackControls/PAUSE" });
        const calls = [];
        const nativePlayer = {
            // Before TIDAL's store is looked for, and so before its player.
            pause: () => calls.push(["pause", store.getState().playbackControls.playbackState]),
            setVolume: volume => calls.push(["volume", volume]),
        };
        const localStorage = memoryStorage({
            "_TIDAL_123playerState": JSON.stringify({ ...saved, setTime: Date.now() - age }),
        });
        const { bridge, events } = await loadAdapter({ store, localStorage, nativePlayer });
        assert.deepEqual(calls.map(([name]) => name), ["pause"]);
        events.length = 0;

        await bridge.settle({ pause: true });
        assert.equal(bridge.getState().playback.isPlaying, resumes);
        await sleep(STORE_EVENT_SETTLE_MS);
        assert.deepEqual(operations(events), [], "not the user's doing");

        // Only the reload's own interruption is made up for.
        await bridge.settle({ pause: true });
        assert.equal(bridge.getState().playback.isPlaying, false);
        await bridge.dispose();
    }
});

test("a queue Attune loaded survives TIDAL's next page load", async () => {
    const { bridge, store } = await loadAdapter();
    // Another current song (RESET), then the rest behind it (APPEND_ELEMENTS).
    await bridge.applySnapshot({
        queue: [
            { entryId: "session-repeat", track: repeatedTrack },
            { entryId: "session-third", track: thirdTrack },
        ],
        currentEntryId: "session-repeat",
        playback: playback(),
    });
    // A skip saves only the elements.
    store.dispatch({ type: "playQueue/MOVE_NEXT" });
    const ids = store.saved.elements.map(element => element.mediaItemId);
    assert.deepEqual(ids, ["202", "303"]);
    // TIDAL drops the whole queue if one song's metadata is missing.
    assert.deepEqual(ids.filter(id => !store.saved.mediaItems[id]), []);
});

test("TIDAL skips upcoming tracks it cannot find and reports them", async () => {
    const { bridge } = await loadAdapter();

    // "Third Track" is searched before "Ghost Song". If searches overlapped,
    // the later one would cancel it (as real TIDAL does) and it would time out.
    const outcome = await bridge.applySnapshot({
        queue: [
            { entryId: "session-current", track: repeatedTrack },
            { entryId: "session-third", track: thirdTrack },
            { entryId: "session-ghost", track: ghostTrack },
            { entryId: "session-copy", track: repeatedTrack },
        ],
        currentEntryId: "session-current",
        playback: playback(),
    });

    assert.deepEqual([...outcome.unavailableEntryIds], ["session-ghost"]);
    assert.deepEqual(
        entryIds(bridge.getState()),
        ["session-current", "session-third", "session-copy"],
        "loaded entries keep their session IDs even after a skipped one",
    );
});

test("TIDAL does not search for entries already in its queue", async () => {
    const { bridge, store } = await loadAdapter();
    const state = bridge.getState();

    // Same entries, reordered: everything is known by entry ID.
    const [current, upcomingA, upcomingB] = state.queue;
    const outcome = await bridge.applySnapshot({
        queue: [current, upcomingB, upcomingA],
        currentEntryId: current.entryId,
        playback: playback(),
    });

    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.deepEqual([...store.searches], []);
    assert.deepEqual(entryIds(bridge.getState()), [current.entryId, upcomingB.entryId, upcomingA.entryId]);
});

test("TIDAL rejects an unplayable current track with a structured error and changes nothing", async () => {
    const { bridge, store } = await loadAdapter();
    const before = entryIds(bridge.getState());

    await assert.rejects(
        bridge.applySnapshot({
            queue: [
                { entryId: "session-ghost", track: ghostTrack },
                { entryId: "session-wrong-isrc", track: { ...repeatedTrack, isrc: "ISRC-DIFFERENT" } },
                { entryId: "session-ok", track: repeatedTrack },
            ],
            currentEntryId: "session-ghost",
            playback: playback(),
        }),
        error => {
            assert.equal(error.code, "trackUnavailable");
            assert.deepEqual([...error.details.entryIds], ["session-ghost"]);
            assert.match(error.message, /No matching TIDAL recording found for "Ghost Song"/);
            return true;
        },
    );
    assert.deepEqual(entryIds(bridge.getState()), before, "TIDAL queue must be untouched");
    assert.deepEqual([...store.searches], ["Ghost Song Nobody"], "the rest is not searched once the current fails");
});

test("TIDAL publishes local changes but not the effects of a remote apply", async () => {
    const { bridge, store, events } = await loadAdapter();

    // Positive control: a user pausing in TIDAL becomes a session operation.
    store.dispatch({ type: "playbackControls/PAUSE" });
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(
        operations(events).map(event => event.data),
        [{ type: "playback.setPlaying", isPlaying: false }],
    );

    // A remote apply changes the queue and play state, but must not echo.
    events.length = 0;
    await bridge.applySnapshot({
        queue: [{ entryId: "session-current", track: repeatedTrack }],
        currentEntryId: "session-current",
        playback: playback(),
    });
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events), []);
});

test("TIDAL position is reported with the time it was captured, not the time it was read", async () => {
    const { bridge, store } = await loadAdapter();

    // TIDAL's position is a sync point: valid at its timestamp, frozen since.
    const syncedAt = Date.now() - 5_000;
    store.getState().playbackControls.latestCurrentTime = 10;
    store.getState().playbackControls.latestCurrentTimeSyncTimestamp = syncedAt;
    const playback = bridge.getState().playback;
    assert.equal(playback.positionMs, 10_000);
    assert.equal(playback.positionCapturedAtMs, syncedAt);

    // An implausible timestamp (other unit, missing) falls back to "now".
    store.getState().playbackControls.latestCurrentTimeSyncTimestamp = 123;
    const before = Date.now();
    assert.ok(bridge.getState().playback.positionCapturedAtMs >= before);
});

test("TIDAL play state: loading is not a pause, a pause is a pause", async () => {
    const { bridge, store } = await loadAdapter();
    const controls = store.getState().playbackControls;

    // While the next track loads, playbackState leaves PLAYING but the
    // intended state stays PLAYING.
    controls.playbackState = "STALLED";
    controls.desiredPlaybackState = "PLAYING";
    assert.equal(bridge.getState().playback.isPlaying, true);

    // After a PAUSE action TIDAL keeps desiredPlaybackState at PLAYING.
    controls.playbackState = "PAUSED";
    controls.desiredPlaybackState = "PLAYING";
    assert.equal(bridge.getState().playback.isPlaying, false);
});

test("TIDAL edits upcoming entries in place without restarting the current track", async () => {
    const { bridge, store } = await loadAdapter();
    const dispatched = [];
    const dispatch = store.dispatch.bind(store);
    store.dispatch = action => { dispatched.push(action.type); dispatch(action); };

    const [current, upcomingA, upcomingB] = bridge.getState().queue.map(entry => entry.entryId);
    store.getState().playbackControls.latestCurrentTime = 42;

    await bridge.applyOperation({ type: "queue.insert", index: 1, entry: { entryId: "session-third", track: thirdTrack } });
    assert.deepEqual(entryIds(bridge.getState()), [current, "session-third", upcomingA, upcomingB]);

    await bridge.applyOperation({ type: "queue.move", entryId: "session-third", toIndex: 3 });
    assert.deepEqual(entryIds(bridge.getState()), [current, upcomingA, upcomingB, "session-third"]);

    await bridge.applyOperation({ type: "queue.move", entryId: upcomingB, toIndex: 1 });
    assert.deepEqual(entryIds(bridge.getState()), [current, upcomingB, upcomingA, "session-third"]);

    await bridge.applyOperation({ type: "queue.remove", entryId: upcomingA });
    assert.deepEqual(entryIds(bridge.getState()), [current, upcomingB, "session-third"]);

    assert.ok(!dispatched.some(type => type === "playQueue/ADD_MEDIA_ITEMS_TO_QUEUE" || type === "playQueue/RESET"),
        `queue was replaced: ${dispatched}`);
    assert.equal(bridge.getState().playback.positionMs, 42_000, "current track kept its position");
});

test("TIDAL reports an unfindable inserted song without changing the queue", async () => {
    const { bridge } = await loadAdapter();
    const before = entryIds(bridge.getState());
    const outcome = await bridge.applyOperation({ type: "queue.insert", index: 1, entry: { entryId: "session-ghost", track: ghostTrack } });
    assert.deepEqual([...outcome.unavailableEntryIds], ["session-ghost"]);
    assert.deepEqual(entryIds(bridge.getState()), before);
});

test("A song another TIDAL listener added is found here when its ID won't load", async () => {
    // From a log: a remote insert put a TIDAL ID this TIDAL had no metadata
    // for straight into the queue, and every state read failed after it.
    const { bridge } = await loadAdapter();
    const before = entryIds(bridge.getState());

    // Unknown ID, but the ISRC finds this catalog's recording.
    const shared = { title: "Fourth Track", artists: ["Artist Four"], isrc: "ISRC-FOURTH", provider: "Tidal", providerTrackId: "999" };
    const found = await bridge.applyOperation({ type: "queue.insert", index: 1, entry: { entryId: "session-shared", track: shared } });
    assert.deepEqual([...found.unavailableEntryIds], []);
    const state = bridge.getState();
    assert.equal(state.queue[1].entryId, "session-shared");
    assert.equal(state.queue[1].track.providerTrackId, "404");

    // Unknown ID and nothing else to go on: reported, the queue unchanged.
    const lost = { ...ghostTrack, provider: "Tidal", providerTrackId: "998" };
    const outcome = await bridge.applyOperation({ type: "queue.insert", index: 1, entry: { entryId: "session-lost", track: lost } });
    assert.deepEqual([...outcome.unavailableEntryIds], ["session-lost"]);
    assert.deepEqual(entryIds(bridge.getState()), [before[0], "session-shared", ...before.slice(1)]);
});

test("TIDAL resetting the position when a track starts is not a seek", async () => {
    const { store, events } = await loadAdapter();
    const set = payload => store.dispatch({ type: "test/SET_PLAYBACK", payload });

    // The next track is requested: position 0 as of now...
    set({ mediaProduct: { productId: "202", referenceId: "upcoming-a" }, latestCurrentTime: 0, latestCurrentTimeSyncTimestamp: Date.now() - 3_000 });
    await sleep(STORE_EVENT_SETTLE_MS);
    events.length = 0;
    // ...and only starts playing 3 s later, when TIDAL syncs to 0 again.
    set({ latestCurrentTime: 0, latestCurrentTimeSyncTimestamp: Date.now() });
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events).map(event => event.data.type), []);

    // A real seek is still reported.
    set({ latestCurrentTime: 90, latestCurrentTimeSyncTimestamp: Date.now() });
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events).map(event => event.data.type), ["playback.seek"]);
});

test("Skipping in TIDAL advances to the new song's start, not the old song's position", async () => {
    const { bridge, store, events } = await loadAdapter();
    // Well into the current song.
    store.dispatch({ type: "test/SET_PLAYBACK", payload: { latestCurrentTime: 75, latestCurrentTimeSyncTimestamp: Date.now() } });
    await sleep(STORE_EVENT_SETTLE_MS);
    events.length = 0;

    store.dispatch({ type: "test/USER_NEXT" });
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    const published = operations(events).map(event => event.data);
    const advance = published.find(op => op.type === "playback.advance");
    assert.ok(advance, `no advance: ${JSON.stringify(published)}`);
    assert.ok(advance.positionMs < 1_500, `advanced to ${advance.positionMs} ms`);
    assert.ok(!published.some(op => op.type === "playback.seek"), JSON.stringify(published));
    assert.ok(bridge.getState().playback.positionMs < 1_500);
});

test("Skipping to a track TIDAL still has loaded advances to its start, not the old song's position", async () => {
    const { bridge, store, events } = await loadAdapter();
    // Verified live: after a repeat-one restart, skipping to the song TIDAL
    // had just moved on to showed it at the click, with the old song's 21.8 s.
    store.dispatch({ type: "test/SET_PLAYBACK", payload: { latestCurrentTime: 21.8, latestCurrentTimeSyncTimestamp: Date.now() } });
    await sleep(STORE_EVENT_SETTLE_MS);
    events.length = 0;

    store.dispatch({ type: "test/USER_NEXT", payload: { showsAfterMs: 0 } });
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    const published = operations(events).map(event => event.data);
    const advance = published.find(op => op.type === "playback.advance");
    assert.ok(advance, `no advance: ${JSON.stringify(published)}`);
    assert.ok(advance.positionMs < 1_500, `advanced to ${advance.positionMs} ms`);
    assert.ok(!published.some(op => op.type === "playback.seek"), JSON.stringify(published));
});

test("TIDAL keeps a paused session paused, at its position, once the loaded track starts", async () => {
    const { bridge, store, events } = await loadAdapter();
    const controls = () => store.getState().playbackControls;

    events.length = 0;
    await bridge.applySnapshot({
        queue: [
            { entryId: "session-current", track: repeatedTrack },
            { entryId: "session-next", track: thirdTrack },
        ],
        currentEntryId: "session-current",
        playback: playback(false, 42_000),
    });
    // Long after TIDAL finished loading (and reset the position once).
    await sleep(TRACK_LOAD_MS * 2 + STORE_EVENT_SETTLE_MS);
    assert.equal(bridge.getState().playback.isPlaying, false);
    assert.notEqual(controls().playbackState, "PLAYING");
    assert.equal(controls().latestCurrentTime, 42);
    assert.equal(store.sdk.activePlayer.position, 42, "the player itself is there, not only the store");
    assert.deepEqual(operations(events), [], "the load and corrections are not local changes");

    // When the session plays on, TIDAL starts from the player's position.
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
    assert.equal(controls().playbackState, "PLAYING");
    assert.ok(Math.abs(controls().latestCurrentTime - 42) < 0.5, `${controls().latestCurrentTime}`);
});

test("The user's queue edits in TIDAL are published as small operations", async () => {
    // Seen live: one removal in TIDAL was sent as a replace of all 78
    // songs, which the server refuses if someone else edited meanwhile.
    const { bridge, store, events } = await loadAdapter();
    await sleep(STORE_EVENT_SETTLE_MS);
    events.length = 0;
    const before = entryIds(bridge.getState());
    const removedUid = store.getState().playQueue.elements[store.getState().playQueue.currentIndex + 1].uid;

    store.dispatch({ type: "playQueue/REMOVE_ELEMENT", payload: { uid: removedUid } });
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events).map(event => event.data), [{ type: "queue.remove", entryId: before[1] }]);

    events.length = 0;
    const view = store.getState().playQueue;
    store.dispatch({ type: "playQueue/ADD_AT_INDEX", payload: { index: view.currentIndex + 1, mediaItemIds: ["303"] } });
    await sleep(STORE_EVENT_SETTLE_MS);
    const published = operations(events).map(event => event.data);
    assert.equal(published.length, 1, JSON.stringify(published));
    assert.equal(published[0].type, "queue.insert");
    assert.equal(published[0].index, 1);
    assert.equal(published[0].entry.track.title, "Third Track");
});

test("TIDAL replaces the queue without restarting the song that keeps playing", async () => {
    const { bridge, store, events } = await loadAdapter();
    // TIDAL's sync point is a few seconds old, as usual while playing.
    store.dispatch({ type: "test/SET_PLAYBACK", payload: { latestCurrentTime: 10, latestCurrentTimeSyncTimestamp: Date.now() - 2_500 } });
    await sleep(STORE_EVENT_SETTLE_MS);
    events.length = 0;
    const [current, upcomingA, upcomingB] = bridge.getState().queue;

    // Replacing (not an in-place edit): same current song, new upcoming list.
    const outcome = await bridge.applyOperation({
        type: "queue.replace",
        entries: [current, { entryId: "session-third", track: thirdTrack }, upcomingB],
        currentEntryId: current.entryId,
    });

    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.deepEqual([...store.loads], [], "the player did not load the song again");
    assert.deepEqual(entryIds(bridge.getState()), [current.entryId, "session-third", upcomingB.entryId]);
    assert.ok(!entryIds(bridge.getState()).includes(upcomingA.entryId));
    const { playback: now } = bridge.getState();
    const position = now.positionMs + (Date.now() - now.positionCapturedAtMs);
    assert.ok(position >= 12_500 && position < 14_000, `position kept, not moved: ${position}`);
    assert.equal(now.isPlaying, true);
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events), [], "nothing echoed as a local change");
});

test("TIDAL applies an empty session queue by unloading the current track", async () => {
    const { bridge, store } = await loadAdapter();
    const outcome = await bridge.applySnapshot({ queue: [], currentEntryId: null, playback: playback(false) });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.equal(store.getState().playbackControls.mediaProduct, null);
    assert.deepEqual(bridge.getState().queue, []);
});

test("TIDAL finds songs by ISRC in batches, without text searches", async () => {
    const { bridge, store } = await loadAdapter();
    const fourth = { title: "Fourth Track", artists: ["Artist Four"], isrc: "ISRC-FOURTH", album: "Fourth Album", durationMs: 210_000 };
    // 25 songs TIDAL doesn't have by ISRC, then the one it has.
    const unknown = Array.from({ length: 25 }, (_, index) => ({
        entryId: `session-unknown-${index}`,
        track: { title: `Ghost ${index}`, artists: ["Nobody"], isrc: `ISRC-GHOST-${index}` },
    }));

    const outcome = await bridge.applySnapshot({
        queue: [
            { entryId: "session-current", track: repeatedTrack },
            { entryId: "session-fourth", track: fourth },
            ...unknown,
        ],
        currentEntryId: "session-current",
        playback: playback(),
    });

    assert.deepEqual(entryIds(bridge.getState()), ["session-current", "session-fourth"]);
    assert.equal(bridge.getState().queue[1].track.title, "Fourth Track (feat. Guest)", "TIDAL's own metadata");
    assert.deepEqual([...outcome.unavailableEntryIds].sort(), unknown.map(entry => entry.entryId).sort());
    assert.ok(store.isrcRequests.every(batch => batch.length <= 20), "at most 20 ISRCs per request");
    assert.equal(store.isrcRequests.flat().length, 27, "every ISRC asked once");
    assert.ok(!store.searches.some(query => query.includes("Repeated") || query.includes("Fourth")), `${store.searches}`);
});

test("TIDAL falls back to text search when its open API isn't there", async () => {
    const { bridge, store } = await loadAdapter({ withOpenApi: false });
    await bridge.applySnapshot({
        queue: [{ entryId: "session-current", track: repeatedTrack }],
        currentEntryId: "session-current",
        playback: playback(),
    });
    assert.deepEqual(entryIds(bridge.getState()), ["session-current"]);
    assert.deepEqual([...store.searches], ["Repeated Track Artist Two"]);
});

test("TIDAL queue entries keep their session IDs across a bridge reload", async () => {
    const first = await loadAdapter();
    await first.bridge.applySnapshot({
        queue: [
            { entryId: "session-current", track: repeatedTrack },
            { entryId: "session-next", track: thirdTrack },
        ],
        currentEntryId: "session-current",
        playback: playback(false, 5_000),
    });
    await first.bridge.dispose();

    const second = await loadAdapter({ store: first.store });
    assert.deepEqual(entryIds(second.bridge.getState()), ["session-current", "session-next"]);
});

test("TIDAL refuses to rewrite the queue while it plays on another device", async () => {
    const { bridge, store } = await loadAdapter();
    store.getState().playQueue.type = "cloud";
    await assert.rejects(
        bridge.applySnapshot({
            queue: [{ entryId: "session-current", track: repeatedTrack }],
            currentEntryId: "session-current",
            playback: playback(),
        }),
        /another device/,
    );
});

test("TIDAL lands a playing session where it is by the time the track starts", async () => {
    const { bridge, store } = await loadAdapter();
    const before = Date.now();
    await bridge.applySnapshot({
        queue: [{ entryId: "session-current", track: repeatedTrack }],
        currentEntryId: "session-current",
        playback: playback(true, 30_000),
    });
    const controls = store.getState().playbackControls;
    assert.equal(controls.playbackState, "PLAYING");
    // 30 s plus the time spent loading, not 0 (TIDAL's own start position).
    const waited = (Date.now() - before) / 1000;
    assert.ok(controls.latestCurrentTime >= 30 + TRACK_LOAD_MS / 1000 - 0.01, `${controls.latestCurrentTime}`);
    assert.ok(controls.latestCurrentTime <= 30 + waited + 0.01, `${controls.latestCurrentTime}`);
});

test("TIDAL settles after attaching: waits for its restore, then stays paused", async () => {
    const { bridge, store, events } = await loadAdapter();
    const set = (type, payload) => store.dispatch({ type, payload });
    const playing = () => store.getState().playbackControls.playbackState === "PLAYING";

    // Like the reload (verified live): empty queue, restored queue, then
    // TIDAL resumes by itself, and once more after Attune has paused.
    set("test/SET_QUEUE", { elements: [] });
    events.length = 0;
    const timers = [
        setTimeout(() => set("test/SET_QUEUE", { elements: [{ uid: "r1", mediaItemId: "101" }, { uid: "r2", mediaItemId: "202" }] }), 100),
        setTimeout(() => set("playbackControls/PLAY"), 400),
        setTimeout(() => set("playbackControls/PLAY"), 1_900),
    ];
    const started = Date.now();
    await bridge.settle({ pause: true });
    timers.forEach(clearTimeout);

    assert.ok(Date.now() - started >= 1_900, "waited past the late resume");
    assert.equal(playing(), false);
    assert.deepEqual(store.getState().playQueue.elements.map(e => e.uid), ["r1", "r2"], "queue kept");
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events), [], "restore, resume and pause are not the user's doing");
});

test("TIDAL turns off shuffle and repeat for a session and puts them back, and leaves autoplay alone", async () => {
    const { bridge, store, events } = await loadAdapter();
    const queue = () => store.getState().playQueue;
    store.dispatch({ type: "playQueue/ENABLE_SHUFFLE_MODE" });
    store.dispatch({ type: "playQueue/SET_REPEAT_MODE", payload: 2 });
    await sleep(STORE_EVENT_SETTLE_MS);
    const order = queue().elements.map(e => e.uid);
    events.length = 0;

    const previous = await bridge.prepareForSession();
    assert.deepEqual(JSON.parse(JSON.stringify(previous)), { shuffle: true, repeatMode: 2, autoPlay: true });
    assert.equal(queue().shuffleModeEnabled, false);
    assert.equal(queue().repeatMode, 0);
    assert.equal(store.getState().settings.autoPlay, true, "autoplay is only read");
    assert.deepEqual(queue().elements.map(e => e.uid), order, "turning shuffle off keeps the order");

    await bridge.restoreAfterSession(previous);
    assert.equal(queue().shuffleModeEnabled, true);
    assert.equal(queue().repeatMode, 2);
    assert.equal(store.getState().settings.autoPlay, true);
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events), []);
});

test("During a session, a repeat press is reported and shuffle keeps its order with the mode off", async () => {
    const { bridge, store, events } = await loadAdapter();
    const queue = () => store.getState().playQueue;
    await bridge.prepareForSession();
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    events.length = 0;

    store.dispatch({ type: "playQueue/SET_REPEAT_MODE", payload: 1 });
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events).map(event => event.data), [{ type: "playback.setRepeat", mode: "one" }]);
    assert.equal(queue().repeatMode, 0, "TIDAL's own repeat is off again");

    await sleep(STORE_EVENT_SETTLE_MS * 2);
    store.dispatch({ type: "playQueue/ENABLE_SHUFFLE_MODE_AND_SHUFFLE_ITEMS" });
    const shuffled = queue().elements.map(e => e.uid);
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.equal(queue().shuffleModeEnabled, false, "TIDAL's shuffle is off again");
    assert.deepEqual(queue().elements.map(e => e.uid), shuffled, "the shuffled order stays");
});

test("TIDAL starts the current song before looking up the rest of a new queue", async () => {
    // Text searches run one at a time; a long playlist used to wait for all of them.
    const store = createStore();
    const order = [];
    let release;
    const held = new Promise(resolve => { release = resolve; });
    const dispatch = store.dispatch;
    store.dispatch = action => {
        if (action?.type === "search/SEARCH_FOR" && action.payload.query.startsWith("Third Track")) {
            order.push("search:third");
            // The results arrive only once the test lets them.
            held.then(() => dispatch(action));
            return undefined;
        }
        if (action?.type === "playQueue/RESET") order.push(`reset:${action.payload.elements.length}`);
        if (action?.type === "playQueue/APPEND_ELEMENTS") order.push(`append:${action.payload.elements.length}`);
        return dispatch(action);
    };
    const { bridge } = await loadAdapter({ store });

    const loading = bridge.applySnapshot({
        queue: [
            { entryId: "session-current", track: repeatedTrack },
            { entryId: "session-third", track: thirdTrack },
            { entryId: "session-ghost", track: ghostTrack },
        ],
        currentEntryId: "session-current",
        playback: playback(),
    });
    const deadline = Date.now() + 2_000;
    while (!order.includes("reset:1") && Date.now() < deadline) await sleep(10);
    assert.ok(order.includes("reset:1"), `the current song was loaded while the rest was still being looked up: ${order}`);
    release();
    const outcome = await loading;

    assert.equal(order.at(-1), "append:1", `the rest is appended behind it: ${order}`);
    assert.deepEqual([...outcome.unavailableEntryIds], ["session-ghost"]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-current", "session-third"]);
});

// A store whose search for "Third Track" waits until `release()`.
function storeWithHeldSearch() {
    const store = createStore();
    let release;
    const held = new Promise(resolve => { release = resolve; });
    const dispatch = store.dispatch;
    store.dispatch = action => {
        if (action?.type === "search/SEARCH_FOR" && action.payload.query.startsWith("Third Track")) {
            held.then(() => dispatch(action));
            return undefined;
        }
        return dispatch(action);
    };
    return { store, release: () => release() };
}
const sessionOfTwo = () => ({
    queue: [
        { entryId: "session-current", track: repeatedTrack },
        { entryId: "session-third", track: thirdTrack },
    ],
    currentEntryId: "session-current",
    playback: playback(),
});

test("A half-loaded queue in TIDAL isn't shared while the rest is looked up", async () => {
    // Seen live (2026-12-10): the lookups outlasted the suppression, and
    // the one song loaded so far replaced everyone's 81.
    const { store, release } = storeWithHeldSearch();
    const { bridge, events } = await loadAdapter({ store });
    const loading = bridge.applySnapshot(sessionOfTwo());
    // TIDAL's store keeps changing while a song loads, which puts the
    // comparison off until the suppression is over.
    for (let i = 0; i < 14; i += 1) {
        store.dispatch({ type: "test/SET_PLAYBACK", payload: { volume: i } });
        await sleep(100);
    }
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(entryIds(bridge.getState()), ["session-current"], "still looking up");
    release();
    await loading;
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events), []);
    assert.deepEqual(entryIds(bridge.getState()), ["session-current", "session-third"]);
});

test("A song the user starts in TIDAL while the rest is looked up is shared", async () => {
    const { store, release } = storeWithHeldSearch();
    const { bridge, events } = await loadAdapter({ store });
    const loading = bridge.applySnapshot(sessionOfTwo());
    await sleep(1_300);
    store.dispatch({ type: "test/SET_QUEUE", payload: { elements: [{ uid: "mine", mediaItemId: "303" }] } });
    release();
    await loading;
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    const [replace] = operations(events);
    assert.equal(replace?.data.type, "queue.replace");
    assert.deepEqual(Array.from(replace.data.entries, item => item.track.title), ["Third Track"]);
});

test("TIDAL's own radio taking over while a song loads gives way to the session", async () => {
    // Seen live (2026-12-10): after a failed start TIDAL had none of the
    // session's songs, and Attune showed it in sync for minutes.
    const store = createStore();
    const dispatch = store.dispatch;
    let tookOver = false;
    store.dispatch = action => {
        const result = dispatch(action);
        if (action?.type === "playQueue/RESET" && !tookOver) {
            tookOver = true;
            setTimeout(() => dispatch({
                type: "playQueue/RESET",
                payload: { currentIndex: 0, elements: [{ uid: "mix-1", mediaItemId: "101" }, { uid: "mix-2", mediaItemId: "303" }] },
            }), 20);
        }
        return result;
    };
    const { bridge, events } = await loadAdapter({ store });
    await bridge.applySnapshot(sessionOfTwo());
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(entryIds(bridge.getState()), ["session-current", "session-third"]);
    assert.deepEqual(operations(events), []);
});

// The queue stays the session's; only the player goes elsewhere.
function storeWhosePlayerGoesElsewhere(times) {
    const store = createStore();
    const dispatch = store.dispatch;
    store.dispatch = action => {
        const result = dispatch(action);
        if (action?.type === "playQueue/RESET" && times > 0) {
            times -= 1;
            setTimeout(() => dispatch({
                type: "test/SET_PLAYBACK",
                payload: { mediaProduct: { productId: "303", referenceId: "mix-1" }, prefilled: false, playbackState: "PLAYING" },
            }), 20);
        }
        return result;
    };
    return store;
}

test("TIDAL's radio reaching the player after the queue was written gives way", async () => {
    // Seen live (2026-12-30): a song ended just as the next was loaded, and
    // TIDAL played its radio for 16 s, with the session's queue, shown in sync.
    const { bridge, events } = await loadAdapter({ store: storeWhosePlayerGoesElsewhere(1) });
    const startedAt = Date.now();
    await bridge.applySnapshot(sessionOfTwo());
    assert.ok(Date.now() - startedAt < 5_000, "without waiting for the timeout");
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(entryIds(bridge.getState()), ["session-current", "session-third"]);
    assert.deepEqual(operations(events), []);
});

test("A TIDAL player that stays on another song is a failure, not a success", async () => {
    const { bridge } = await loadAdapter({ store: storeWhosePlayerGoesElsewhere(Infinity) });
    await assert.rejects(bridge.applySnapshot(sessionOfTwo()), /stayed on another song/);
});

test("A song that takes over a second to start isn't started over by the retry", async () => {
    // Seen live (2026-12-30): PLAY loads for 0.7 s, and it plays 0.55-1.8 s
    // after that. A PLAY before then begins all of it again.
    const store = createStore();
    const dispatch = store.dispatch;
    const set = payload => dispatch({ type: "test/SET_PLAYBACK", payload });
    let timers = [];
    let plays = 0;
    store.dispatch = action => {
        if (action?.type !== "playbackControls/PLAY") return dispatch(action);
        plays += 1;
        timers.forEach(clearTimeout);
        set({ prefilled: true, playbackState: "NOT_PLAYING" });
        timers = [
            setTimeout(() => set({ prefilled: false }), 700),
            setTimeout(() => dispatch(action), 2_500),
        ];
        return undefined;
    };
    const { bridge } = await loadAdapter({ store });
    await bridge.applySnapshot(sessionOfTwo());
    assert.equal(plays, 1);
    assert.equal(bridge.getState().playback.isPlaying, true);
});

test("A seek that TIDAL loads for over a second while the song starts isn't started over", async () => {
    // Seen live (2026-12-30): TIDAL stalled after the seek, and a PLAY every
    // second kept it silent for 4 s and lost the seek.
    const store = createStore();
    const dispatch = store.dispatch;
    const set = payload => dispatch({ type: "test/SET_PLAYBACK", payload });
    const { bridge, events } = await loadAdapter({ store });
    const applied = bridge.applySnapshot(sessionOfTwo());
    await sleep(TRACK_LOAD_MS + 200);
    events.length = 0;
    let plays = 0;
    let arrives = null;
    const load = () => {
        clearTimeout(arrives);
        arrives = setTimeout(() => {
            store.sdk.activePlayer.ahead = null;
            set({ playbackState: "PLAYING", latestCurrentTime: 90, latestCurrentTimeSyncTimestamp: Date.now() });
        }, 1_800);
    };
    store.dispatch = action => {
        if (action?.type !== "playbackControls/PLAY") return dispatch(action);
        plays += 1;
        return load();
    };
    // The store takes the seek back at once; the player says the old position.
    store.sdk.activePlayer.ahead = { from: 1, at: Date.now() };
    set({ playbackState: "STALLED", latestCurrentTime: 1, latestCurrentTimeSyncTimestamp: Date.now() });
    load();
    await applied;
    await sleep(STORE_EVENT_SETTLE_MS + 600);
    assert.equal(plays, 0);
    const [{ data: shared }, ...others] = operations(events);
    assert.equal(shared.type, "playback.seek");
    assert.ok(Math.abs(shared.positionMs - 90_500) < 1_500, `${shared.positionMs}`);
    assert.deepEqual(others, []);
});

test("Songs TIDAL has already stay behind a song while it starts", async () => {
    // Seen live (2026-12-30): with nothing behind it, TIDAL's radio started.
    const store = createStore();
    const { bridge } = await loadAdapter({ store });
    const session = sessionOfTwo();
    await bridge.applySnapshot(session);
    let shortest = Infinity;
    const dispatch = store.dispatch;
    store.dispatch = action => {
        if (action?.type === "playQueue/RESET") shortest = Math.min(shortest, action.payload.elements.length);
        return dispatch(action);
    };
    const [current, next] = session.queue;
    await bridge.applySnapshot({ ...session, queue: [next, current], currentEntryId: next.entryId });
    assert.equal(shortest, 2);
});

test("TIDAL takes a paused song whose player only seeks once it plays", async () => {
    // Seen live (2026-12-30): each paused load took 10 s and left 90 seeks.
    const store = createStore();
    store.sdk.activePlayer.seeksWaitForStart = true;
    const { bridge } = await loadAdapter({ store });
    const startedAt = Date.now();
    await bridge.applySnapshot({
        queue: [{ entryId: "session-current", track: repeatedTrack }],
        currentEntryId: "session-current",
        playback: playback(false, 42_000),
    });
    assert.ok(Date.now() - startedAt < 4_000, `took ${Date.now() - startedAt} ms`);
    assert.ok(store.sdk.activePlayer.waitingSeeks.length <= 2, `${store.sdk.activePlayer.waitingSeeks}`);
    assert.equal(bridge.getState().playback.positionMs, 42_000);

    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
    const { isPlaying, positionMs } = bridge.getState().playback;
    assert.equal(isPlaying, true);
    assert.ok(Math.abs(positionMs - 42_000) < 2_000, `${positionMs}`);
});

test("TIDAL paused far into another song joins a paused session at the session's position", async () => {
    // Seen live (2026-12-30): its player still said 80 s, which was then
    // shared as the user's seek.
    const store = createStore();
    Object.assign(store.sdk.activePlayer, { seeksWaitForStart: true, hasItAlready: true });
    const { bridge, events } = await loadAdapter({ store });
    store.sdk.activePlayer.keepsPositionMs = 80_300;
    const startedAt = Date.now();
    await bridge.applySnapshot({ ...sessionOfTwo(), playback: playback(false, 42_000) });
    assert.ok(Date.now() - startedAt < 4_000, `took ${Date.now() - startedAt} ms`);
    assert.ok(store.sdk.activePlayer.waitingSeeks.length <= 2, `${store.sdk.activePlayer.waitingSeeks}`);
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
    await sleep(1_000);
    const { positionMs, positionCapturedAtMs } = bridge.getState().playback;
    assert.ok(Math.abs(positionMs + Date.now() - positionCapturedAtMs - 43_500) < 1_500, `${positionMs}`);
    assert.deepEqual(operations(events), []);
});

test("TIDAL jumping to where the song was before a restart isn't the user's seek", async () => {
    // Seen live (2026-12-30), repeat one with six apps: the player said 0
    // after the load, then started at the song's end, and that was shared.
    const { bridge, store, events } = await loadAdapter();
    store.dispatch({ type: "playbackControls/TIME_UPDATE", payload: 80 });
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    Object.assign(store.sdk.activePlayer, { keepsPositionMs: 80_000, saysZeroMeanwhile: true });
    await bridge.applySnapshot({ ...sessionOfTwo(), playback: playback(true, 0) });
    await sleep(1_000);
    assert.deepEqual(operations(events), []);
    const { positionMs, positionCapturedAtMs } = bridge.getState().playback;
    assert.ok(positionMs + Date.now() - positionCapturedAtMs < 10_000, `${positionMs}`);
});

test("A restart before TIDAL carried out the seek before it isn't answered with that seek", async () => {
    // Seen live (2026-12-30), repeat one: the session sought to the song's
    // end, TIDAL's player still played its start, and the song restarted.
    const { bridge, store, events } = await loadAdapter();
    await bridge.applySnapshot(sessionOfTwo());
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-current", positionMs: 90_000 });
    store.sdk.activePlayer.ahead = { from: 5, at: Date.now() };
    await sleep(600);
    events.length = 0;
    const dispatch = store.dispatch;
    store.dispatch = action => {
        if (action?.type === "playbackControls/SEEK") store.sdk.activePlayer.ahead = null;
        return dispatch(action);
    };
    await bridge.applySnapshot({ ...sessionOfTwo(), playback: playback(true, 0) });
    await sleep(1_000);
    assert.deepEqual(operations(events), []);
    const { positionMs, positionCapturedAtMs } = bridge.getState().playback;
    assert.ok(positionMs + Date.now() - positionCapturedAtMs < 10_000, `${positionMs}`);
});

// Seen live (2026-12-30): TIDAL started such a song at 0:00.
async function pausedAt42() {
    const store = createStore();
    Object.assign(store.sdk.activePlayer, { seeksWaitForStart: true, losesWaitingSeeks: true });
    const { bridge, events } = await loadAdapter({ store });
    const session = sessionOfTwo();
    await bridge.applySnapshot({ ...session, playback: playback(false, 42_000) });
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    const position = () => {
        const { isPlaying, positionMs, positionCapturedAtMs } = bridge.getState().playback;
        return positionMs + (isPlaying ? Date.now() - positionCapturedAtMs : 0);
    };
    const press = type => store.dispatch({ type: `playbackControls/${type}` });
    return { store, bridge, events, position, press };
}

test("Play pressed in TIDAL starts a song loaded paused where the session is", async () => {
    const { events, position, press } = await pausedAt42();
    press("PLAY");
    await sleep(1_500);
    assert.ok(Math.abs(position() - 43_500) < 1_500, `${position()}`);
    assert.deepEqual(operations(events).map(event => event.data),
        [{ type: "playback.setPlaying", isPlaying: true }], "one press, and no seek");
});

test("A pause right after that press in TIDAL is kept and shared", async () => {
    const { bridge, events, press } = await pausedAt42();
    press("PLAY");
    await sleep(150);
    press("PAUSE");
    await sleep(1_500);
    assert.equal(bridge.getState().playback.isPlaying, false);
    assert.deepEqual(operations(events).map(event => event.data.isPlaying), [true, false]);
});

test("The session's pause right after that press in TIDAL wins", async () => {
    const { bridge, events, press } = await pausedAt42();
    press("PLAY");
    await sleep(150);
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    await sleep(1_500);
    assert.equal(bridge.getState().playback.isPlaying, false);
    assert.equal(operations(events).length, 1);
});

test("A song TIDAL already had is at the session's position right after a paused load", async () => {
    // Seen live (2026-12-30): 3:25 was read as 0.
    const store = createStore();
    const { bridge } = await loadAdapter({ store });
    const session = sessionOfTwo();
    await bridge.applySnapshot({ queue: session.queue.slice(1), currentEntryId: "session-third", playback: playback(false, 0) });
    store.sdk.activePlayer.hasItAlready = true;
    await bridge.applySnapshot({ ...session, queue: session.queue.slice(0, 1), playback: playback(false, 42_000) });
    assert.equal(bridge.getState().playback.positionMs, 42_000);
});

// Seen live (2026-12-30): each seek in a song's first half second was undone.
async function seekWhileStarting(seekTo, { afterMs = 200, play = null } = {}) {
    const { bridge, store, events } = await loadAdapter();
    const session = sessionOfTwo();
    await bridge.applySnapshot({ queue: session.queue.slice(1), currentEntryId: "session-third", playback: playback(false, 0) });
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    const starting = play
        ? play(bridge, store)
        : bridge.applySnapshot({ ...session, playback: playback(true, 0) });
    await sleep(TRACK_LOAD_MS + afterMs);
    store.dispatch({ type: "playbackControls/SEEK", payload: seekTo });
    await starting;
    await sleep(1_500);
    const { positionMs, positionCapturedAtMs } = bridge.getState().playback;
    return { position: positionMs + Date.now() - positionCapturedAtMs, shared: operations(events).map(event => event.data) };
}

test("A seek in TIDAL while the session's song starts is kept and shared", async () => {
    // The last one just after the start has settled.
    for (const afterMs of [50, 400, 700]) {
        const { position, shared } = await seekWhileStarting(90, { afterMs });
        assert.ok(position > 90_000 && position < 95_000, `${position}`);
        assert.deepEqual(shared.map(op => [op.type, op.entryId]), [["playback.seek", "session-current"]], JSON.stringify(shared));
        assert.ok(shared[0].positionMs >= 90_000 && shared[0].positionMs < 92_000, `${shared[0].positionMs}`);
    }
});

test("A seek right after pressing Play in TIDAL is kept and shared", async () => {
    const { position, shared } = await seekWhileStarting(90, {
        play: async (bridge, store) => store.dispatch({ type: "playbackControls/PLAY" }),
    });
    assert.ok(position > 90_000 && position < 95_000, `${position}`);
    assert.deepEqual(shared.map(op => op.type), ["playback.setPlaying", "playback.seek"]);
});

test("A seek that waited in TIDAL's player isn't the user's in the next song", async () => {
    // Seen live (2026-12-30): paused at 30 s, the next song jumped there.
    const store = createStore();
    store.sdk.activePlayer.seeksWaitForStart = true;
    const { bridge, events } = await loadAdapter({ store });
    const session = sessionOfTwo();
    await bridge.applySnapshot({ queue: session.queue.slice(1), currentEntryId: "session-third", playback: playback(false, 42_000) });
    // The user moves it on while paused: that one waits as well.
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    store.dispatch({ type: "playbackControls/SEEK", payload: 77 });
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    await bridge.applySnapshot({ ...session, playback: playback(true, 0) });
    await sleep(700);
    const { positionMs, positionCapturedAtMs } = bridge.getState().playback;
    assert.ok(positionMs + Date.now() - positionCapturedAtMs < 5_000, `${positionMs}`);
    assert.deepEqual(operations(events), []);
});

test("A seek that TIDAL's player carried out but its store lost is shared", async () => {
    // Seen live (2026-12-30), in 2 of 63 seeks.
    const { bridge, store, events } = await loadAdapter();
    await bridge.applySnapshot(sessionOfTwo());
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    store.dispatch({ type: "playbackControls/SEEK", payload: 90 });
    store.sdk.activePlayer.ahead = { from: 90, at: Date.now() };
    await sleep(60);
    store.dispatch({ type: "playbackControls/TIME_UPDATE", payload: 1.5 });
    await sleep(2_200);
    const [{ data: shared }, ...others] = operations(events).filter(event => event.data.positionMs > 10_000);
    assert.equal(shared.type, "playback.seek");
    assert.ok(Math.abs(shared.positionMs - 91_400) < 1_000, `${shared.positionMs}`);
    assert.deepEqual(others, []);
});

test("A seek that TIDAL's player takes seconds to carry out isn't taken back", async () => {
    // Seen live (2026-12-30): to the end of a song, which had to load first.
    const { bridge, store, events } = await loadAdapter();
    await bridge.applySnapshot(sessionOfTwo());
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    store.sdk.activePlayer.ahead = { from: 1, at: Date.now() };
    store.dispatch({ type: "playbackControls/SEEK", payload: 90 });
    await sleep(3_000);
    const shared = operations(events).map(event => event.data);
    assert.equal(shared.length, 1, JSON.stringify(shared));
    assert.ok(Math.abs(shared[0].positionMs - 90_000) < 1_000, `${shared[0].positionMs}`);
    assert.ok(bridge.getState().playback.positionMs >= 90_000);
});

test("The session's seek that TIDAL's store lost is corrected, not shared", async () => {
    const { bridge, store, events } = await loadAdapter();
    await bridge.applySnapshot(sessionOfTwo());
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    const applied = bridge.applyOperation({ type: "playback.seek", entryId: "session-current", positionMs: 90_000 });
    store.sdk.activePlayer.ahead = { from: 90, at: Date.now() };
    await sleep(130);
    store.dispatch({ type: "playbackControls/TIME_UPDATE", payload: 1.5 });
    await applied;
    await sleep(2_400);
    const { positionMs, positionCapturedAtMs } = bridge.getState().playback;
    assert.ok(Math.abs(positionMs + Date.now() - positionCapturedAtMs - 92_600) < 1_000, `${positionMs}`);
    assert.deepEqual(operations(events).filter(event => event.data.positionMs > 10_000), []);
});

test("The session's seek that TIDAL's store takes back at once isn't shared as the user's", async () => {
    // Seen live (2026-12-30), 1 of 20 seeks: 0.13 s after it the store was
    // back at the old position. Everyone was sent there for 3.5 s.
    const { bridge, store, events } = await loadAdapter();
    await bridge.applySnapshot(sessionOfTwo());
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    const applied = bridge.applyOperation({ type: "playback.seek", entryId: "session-current", positionMs: 5_000 });
    await sleep(130);
    store.sdk.activePlayer.ahead = { from: 5.1, at: Date.now() };
    const old = (await store.getState()).playbackControls.latestCurrentTime;
    assert.equal(old, 5);
    store.dispatch({ type: "playbackControls/TIME_UPDATE", payload: 1.6 });
    await applied;
    await sleep(1_500);
    assert.deepEqual(operations(events), []);
});

/** TIDAL loads for `loads[n]` ms after its nth seek (or PLAY), then goes on. */
function storeThatLoads(store, type, loads) {
    const dispatch = store.dispatch;
    const seeks = [];
    let timer = null;
    store.dispatch = action => {
        if (action?.type === "playbackControls/SEEK") seeks.push(action.payload);
        if (action?.type !== type || store.getState().playbackControls.prefilled) return dispatch(action);
        const ms = loads.shift() ?? 60;
        clearTimeout(timer);
        if (type === "playbackControls/PLAY") {
            timer = setTimeout(() => dispatch(action), ms);
            return undefined;
        }
        const result = dispatch(action);
        dispatch({ type: "test/SET_PLAYBACK", payload: { playbackState: "STALLED", desiredPlaybackState: "PLAYING" } });
        timer = setTimeout(() => dispatch({
            type: "test/SET_PLAYBACK",
            payload: { playbackState: "PLAYING", latestCurrentTimeSyncTimestamp: Date.now() },
        }), ms);
        return result;
    };
    return seeks;
}

const livePositionOf = bridge => {
    const { positionMs, positionCapturedAtMs } = bridge.getState().playback;
    return positionMs + Date.now() - positionCapturedAtMs;
};

test("TIDAL lines up again after a seek it had to load", async () => {
    const store = createStore();
    const { bridge, events } = await loadAdapter({ store });
    await bridge.applySnapshot(sessionOfTwo());
    await sleep(STORE_EVENT_SETTLE_MS + 300);
    events.length = 0;
    const seeks = storeThatLoads(store, "playbackControls/SEEK", [700]);
    const at = Date.now();
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-current", positionMs: 90_000 });
    await sleep(600);
    const behind = 90_000 + Date.now() - at - livePositionOf(bridge);
    assert.ok(Math.abs(behind) <= 300, `${behind} ms behind`);
    assert.equal(seeks.length, 2);
    assert.deepEqual(operations(events), []);
});

test("TIDAL lines up after a late start, and leaves one in time alone", async () => {
    for (const [ms, corrections] of [[700, 1], [50, 0]]) {
        const store = createStore();
        const { bridge, events } = await loadAdapter({ store });
        await bridge.applySnapshot(sessionOfTwo());
        await sleep(STORE_EVENT_SETTLE_MS + 300);
        await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
        await sleep(STORE_EVENT_SETTLE_MS + 300);
        events.length = 0;
        const { positionMs } = bridge.getState().playback;
        const seeks = storeThatLoads(store, "playbackControls/PLAY", [ms]);
        const at = Date.now();
        await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
        const behind = positionMs + Date.now() - at - livePositionOf(bridge);
        assert.ok(Math.abs(behind) <= 300, `${behind} ms behind`);
        // The first puts the player where it was paused.
        assert.equal(seeks.length, 1 + corrections);
        await sleep(STORE_EVENT_SETTLE_MS + 300);
        assert.deepEqual(operations(events), []);
    }
});

test("What the user does in TIDAL while it lines up is shared", async () => {
    for (const [action, expected] of [
        [{ type: "playbackControls/PAUSE" }, { type: "playback.setPlaying", isPlaying: false }],
        [{ type: "playbackControls/SEEK", payload: 60 }, { type: "playback.seek" }],
    ]) {
        const store = createStore();
        const { bridge, events } = await loadAdapter({ store });
        await bridge.applySnapshot(sessionOfTwo());
        await sleep(STORE_EVENT_SETTLE_MS + 300);
        events.length = 0;
        const applied = bridge.applyOperation({ type: "playback.seek", entryId: "session-current", positionMs: 90_000 });
        await sleep(200);
        store.dispatch(action);
        await applied;
        await sleep(1_000);
        const [{ data: shared }, ...others] = operations(events);
        assert.equal(shared.type, expected.type);
        if (expected.type === "playback.seek") assert.ok(Math.abs(shared.positionMs - 60_300) < 900, `${shared.positionMs}`);
        else assert.equal(shared.isPlaying, false);
        assert.deepEqual(others, []);
    }
});

/** Like TIDAL's, the store says where it last synced once paused, until a seek. */
function storeThatPausesBehind(store) {
    const { dispatch } = store;
    store.dispatch = action => {
        const { latestCurrentTime, latestCurrentTimeSyncTimestamp } = store.getState().playbackControls;
        const result = dispatch(action);
        if (action?.type === "playbackControls/PAUSE") {
            dispatch({ type: "test/SET_PLAYBACK", payload: { latestCurrentTime, latestCurrentTimeSyncTimestamp } });
        }
        return result;
    };
}

/** The session pauses as its runtime does it: then to where it paused. */
async function pauseLikeTheRuntime(bridge) {
    const pausedAt = livePositionOf(bridge);
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-current", positionMs: pausedAt });
    return pausedAt;
}

test("A seek in TIDAL just before or after someone else's pause is kept and shared", async () => {
    // Seen live (2026-12-30): lost in 5 of 5, up to 0.2 s before the pause
    // came and up to 0.3 s after it.
    for (const afterMs of [-400, -120, -10, 5, 100, 250, 400]) {
        const store = createStore();
        const { bridge, events } = await loadAdapter({ store });
        storeThatPausesBehind(store);
        await bridge.applySnapshot(sessionOfTwo());
        await sleep(2_000);
        events.length = 0;
        const click = () => store.dispatch({ type: "playbackControls/SEEK", payload: 90 });
        if (afterMs < 0) {
            click();
            await sleep(-afterMs);
            await pauseLikeTheRuntime(bridge);
        } else {
            const pausing = pauseLikeTheRuntime(bridge);
            await sleep(afterMs);
            click();
            await pausing;
        }
        await sleep(1_200);
        const { isPlaying, positionMs } = bridge.getState().playback;
        const shared = operations(events).map(event => event.data).filter(op => op.type !== "playback.setPlaying");
        assert.equal(isPlaying, false);
        assert.deepEqual(shared.map(op => op.type), ["playback.seek"], `${afterMs} ms: ${JSON.stringify(shared)}`);
        assert.ok(Math.abs(shared[0].positionMs - 90_000) < 700, `${afterMs} ms: ${shared[0].positionMs}`);
        // Sought well before the pause, the session's position has it.
        assert.ok(Math.abs(positionMs - 90_000) < 700, `${afterMs} ms: TIDAL at ${positionMs}`);
    }
});

test("Someone else's pause and seeks alone aren't shared as TIDAL's", async () => {
    const store = createStore();
    const { bridge, events } = await loadAdapter({ store });
    storeThatPausesBehind(store);
    await bridge.applySnapshot(sessionOfTwo());
    await sleep(2_500);
    events.length = 0;
    const pausedAt = await pauseLikeTheRuntime(bridge);
    await sleep(1_000);
    assert.ok(Math.abs(bridge.getState().playback.positionMs - pausedAt) < 300);
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-current", positionMs: 90_000 });
    await sleep(600);
    // Back to where it paused, soon after.
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-current", positionMs: pausedAt });
    await sleep(600);
    assert.ok(Math.abs(bridge.getState().playback.positionMs - pausedAt) < 300);
    assert.deepEqual(operations(events), []);
});

// A hidden, paused page: its timers come a minute late, a worker's on time.
// Like a browser's, they only work when called on the window.
function hiddenPage({ Worker, lateMs = 60_000 }) {
    const onWindow = timer => function (...args) {
        if (this && !("window" in this)) throw new TypeError("Illegal invocation");
        return timer(...args);
    };
    return {
        setTimeout: onWindow((callback, ms) => {
            const timer = setTimeout(callback, ms + lateMs);
            // Late ones mustn't hold up the test run's end. Ones on time are
            // waited for: Node 22 ends the run when only unref'd ones are left.
            return lateMs ? timer.unref() : timer;
        }),
        clearTimeout: onWindow(clearTimeout),
        Blob: class { constructor([source]) { this.source = source; } },
        URL: { createObjectURL: blob => blob.source },
        Worker,
    };
}

test("TIDAL's waits keep time while its window is hidden and paused", async () => {
    // Seen live (2026-12-30): a paused load took over 45 s.
    let running = 0;
    class Worker {
        constructor(source) {
            running += 1;
            const scope = vm.createContext({
                setTimeout,
                clearTimeout,
                postMessage: data => setImmediate(() => this.onmessage?.({ data })),
            });
            vm.runInContext(source, scope);
            this.postMessage = data => setImmediate(() => scope.onmessage({ data }));
        }
        terminate() { running -= 1; }
    }
    const { bridge } = await loadAdapter({ globals: hiddenPage({ Worker }) });
    const startedAt = Date.now();
    const session = sessionOfTwo();
    await bridge.applySnapshot({ ...session, playback: { ...session.playback, isPlaying: false } });
    assert.ok(Date.now() - startedAt < 5_000);
    assert.deepEqual(entryIds(bridge.getState()), ["session-current", "session-third"]);
    assert.equal(running, 1);
    await bridge.dispose();
    assert.equal(running, 0);
});

test("TIDAL's waits end without a worker, or with one that never answers", async () => {
    class Refused { constructor() { throw new Error("blocked by the page's policy"); } }
    class Silent { postMessage() {} terminate() {} }
    for (const Worker of [Refused, Silent]) {
        const globals = hiddenPage({ Worker, lateMs: 0 });
        const { bridge } = await loadAdapter({ globals });
        await bridge.applySnapshot(sessionOfTwo());
        assert.deepEqual(entryIds(bridge.getState()), ["session-current", "session-third"]);
    }
});

test("Attune's own seek that TIDAL carries out late isn't shared as the user's", async () => {
    // Seen live (2026-12-20): a song took 4 s to load, the seek landed
    // after that, and everyone was sent back to where it aimed.
    const store = createStore();
    const dispatch = store.dispatch;
    store.dispatch = action => {
        if (action?.type !== "playbackControls/SEEK") return dispatch(action);
        setTimeout(() => dispatch(action), 2_200);
        return undefined;
    };
    const { bridge, events } = await loadAdapter({ store });
    const set = payload => dispatch({ type: "test/SET_PLAYBACK", payload });
    set({ latestCurrentTime: 12, latestCurrentTimeSyncTimestamp: Date.now() });
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    events.length = 0;
    const { currentEntryId } = bridge.getState();
    await bridge.applyOperation({ type: "playback.seek", entryId: currentEntryId, positionMs: 60_000 });
    await sleep(1_500);
    assert.ok(bridge.getState().playback.positionMs >= 60_000, "the seek landed");
    assert.deepEqual(operations(events), []);

    // Positive control: the user seeks.
    set({ latestCurrentTime: 90, latestCurrentTimeSyncTimestamp: Date.now() });
    await sleep(STORE_EVENT_SETTLE_MS);
    assert.deepEqual(operations(events).map(event => event.data.type), ["playback.seek"]);
});

test("TIDAL starts a replace's new song where the replace says (protocol 2)", async () => {
    const { bridge, store } = await loadAdapter();
    await bridge.applySnapshot({
        queue: [{ entryId: "session-current", track: repeatedTrack }],
        currentEntryId: "session-current",
        playback: playback(true, 0),
    });

    await bridge.applyOperation({
        type: "queue.replace",
        entries: [{ entryId: "session-third", track: thirdTrack }],
        currentEntryId: "session-third",
        playback: { positionMs: 48_000, isPlaying: false },
    });
    await sleep(TRACK_LOAD_MS * 2 + STORE_EVENT_SETTLE_MS);

    const state = bridge.getState();
    assert.equal(state.currentEntryId, "session-third");
    assert.equal(state.playback.isPlaying, false);
    assert.equal(store.getState().playbackControls.latestCurrentTime, 48);
});

test("TIDAL searches through its open API in parallel, not one at a time", async () => {
    // Verified live: `search/SEARCH_FOR` cancels a search still in flight,
    // while the open API's /searchResults answered 20 at once in 670 ms.
    const store = createStore();
    let running = 0;
    let most = 0;
    const queries = [];
    store.openApi.endpoints.getSearchResults = {
        initiate: args => async () => {
            queries.push(args.filter.query);
            running += 1;
            most = Math.max(most, running);
            await sleep(30);
            running -= 1;
            const query = args.filter.query.toLowerCase();
            const hits = Object.entries(store.getState().content.mediaItems)
                .filter(([, item]) => query.includes(item.title.toLowerCase()));
            const track = ([id, item]) => ({
                id,
                type: "tracks",
                attributes: {
                    title: item.title,
                    isrc: item.isrc ?? null,
                    duration: `PT${Math.floor(item.duration / 60)}M${item.duration % 60}S`,
                    availability: ["STREAM"],
                },
                relationships: {
                    artists: { data: item.artists.map((_, index) => ({ id: `${id}-artist-${index}`, type: "artists" })) },
                    albums: { data: [{ id: `${id}-album`, type: "albums" }] },
                },
            });
            return {
                data: {
                    data: [{
                        id: "search-id",
                        type: "searchResults",
                        relationships: { tracks: { data: hits.map(([id]) => ({ id, type: "tracks" })) } },
                    }],
                    included: hits.flatMap(([id, item]) => [
                        track([id, item]),
                        ...item.artists.map((artist, index) => ({ id: `${id}-artist-${index}`, type: "artists", attributes: { name: artist.name } })),
                        { id: `${id}-album`, type: "albums", attributes: { title: item.album.title } },
                    ]),
                },
            };
        },
    };
    const { bridge } = await loadAdapter({ store });
    // No ISRCs, as from another provider: every song is a text search.
    const plain = ({ isrc, ...track }) => track;

    const outcome = await bridge.applySnapshot({
        queue: [
            { entryId: "session-third", track: thirdTrack },
            { entryId: "session-repeat", track: plain(repeatedTrack) },
            { entryId: "session-current", track: { title: "Current Track", artists: ["Artist One"] } },
            { entryId: "session-ghost", track: ghostTrack },
        ],
        currentEntryId: "session-third",
        playback: playback(),
    });

    assert.deepEqual([...outcome.unavailableEntryIds], ["session-ghost"]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-third", "session-repeat", "session-current"]);
    assert.deepEqual([...store.searches], [], "the app's one-at-a-time search wasn't used");
    assert.ok(most >= 3, `the upcoming songs were searched at the same time (at most ${most} at once)`);
    assert.ok(queries.includes("Ghost Song Nobody"));
});

test("A song started from the session begins where the session says, whatever TIDAL's old sync point", async () => {
    const { bridge, store } = await loadAdapter();
    // TIDAL's sync point is from the last play, pause or seek: a minute ago.
    store.dispatch({ type: "test/SET_PLAYBACK", payload: { latestCurrentTime: 10, latestCurrentTimeSyncTimestamp: Date.now() - 60_000 } });
    await sleep(STORE_EVENT_SETTLE_MS);
    const [, next] = entryIds(bridge.getState());

    await bridge.applyOperation({ type: "playback.advance", targetEntryId: next, positionMs: 0, isPlaying: true });
    const state = bridge.getState();
    assert.equal(state.currentEntryId, next);
    const position = state.playback.positionMs + (Date.now() - state.playback.positionCapturedAtMs);
    assert.ok(position < 5_000, `the new song is ${position} ms in`);
});

test("Clicking another song in TIDAL starts it at 0, not where the old start time runs on to", async () => {
    const { bridge, store } = await loadAdapter();
    // The current song started 70 s ago: TIDAL keeps "0 s at its start".
    store.dispatch({ type: "test/SET_PLAYBACK", payload: { latestCurrentTime: 0, latestCurrentTimeSyncTimestamp: Date.now() - 70_000 } });
    await sleep(STORE_EVENT_SETTLE_MS);

    // Verified live: the clicked song shows for about 150 ms with position 0
    // and the previous song's start time, before TIDAL writes its own.
    store.dispatch({
        type: "test/SET_PLAYBACK",
        payload: { mediaProduct: { productId: "202", referenceId: "upcoming-b" } },
    });
    store.getState().playQueue.currentIndex = 3;
    const playback = bridge.getState().playback;
    const position = playback.positionMs + (Date.now() - playback.positionCapturedAtMs);
    assert.ok(position < 1_500, `the clicked song reads ${position} ms in`);
});

test("TIDAL recommends its track radio for autoplay, without the song itself or touching the queue", async () => {
    const { bridge, store, events } = await loadAdapter();
    const queueBefore = JSON.stringify(store.getState().playQueue);
    const tracks = await bridge.recommend({
        entryId: "seed",
        track: { title: "Current Track", artists: ["Artist One"], provider: "Tidal", providerTrackId: "101" },
    });
    assert.deepEqual(Array.from(tracks, track => [track.title, track.provider, track.providerTrackId]), [
        ["Repeated Track", "Tidal", "202"],
        ["Third Track", "Tidal", "303"],
    ]);
    assert.equal(tracks[0].durationMs, 200_000);
    assert.equal(JSON.stringify(store.getState().playQueue), queueBefore);
    assert.deepEqual(operations(events), []);
});

test("During a session TIDAL's autoplay is only followed: its changes are reported", async () => {
    const { bridge, store, events } = await loadAdapter();
    const changes = () => events.filter(event => event.type === "Autoplay").map(event => ({ ...event.data }));
    await bridge.prepareForSession();
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    assert.equal(store.getState().settings.autoPlay, true);

    store.dispatch({ type: "settings/SET_AUTOPLAY", payload: false });
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    store.dispatch({ type: "settings/SET_AUTOPLAY", payload: true });
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    assert.deepEqual(changes(), [{ enabled: false }, { enabled: true }]);
    assert.equal(store.getState().settings.autoPlay, true, "the user's choice stays");
});

test("TIDAL's own radio after the session's last song is paused and not shared", async () => {
    const { bridge, store, events } = await loadAdapter();
    const set = (type, payload) => store.dispatch({ type, payload });
    await bridge.prepareForSession();
    // The session's last song, 2 s before its end.
    set("test/SET_QUEUE", { elements: [{ uid: "last", mediaItemId: "101" }] });
    set("test/SET_PLAYBACK", { playbackState: "PLAYING", latestCurrentTime: 178, latestCurrentTimeSyncTimestamp: Date.now() });
    await sleep(STORE_EVENT_SETTLE_MS * 3);
    events.length = 0;

    // With autoplay on, TIDAL plays the song's radio (`mix/PLAY_MIX`,
    // which replaces the queue).
    set("test/SET_QUEUE", { elements: [{ uid: "mix-1", mediaItemId: "202" }] });
    set("test/SET_PLAYBACK", { playbackState: "PLAYING", latestCurrentTime: 0, latestCurrentTimeSyncTimestamp: Date.now() });
    await sleep(STORE_EVENT_SETTLE_MS * 3);
    assert.equal(events.filter(event => event.type === "OwnAutoplay").length, 1);
    assert.deepEqual(operations(events), [], "nothing reaches the session");
    assert.notEqual(store.getState().playbackControls.playbackState, "PLAYING", "paused");
});

test("With autoplay off, a song the user starts after the last one is shared", async () => {
    const { bridge, store, events } = await loadAdapter();
    const set = (type, payload) => store.dispatch({ type, payload });
    set("settings/SET_AUTOPLAY", false);
    await bridge.prepareForSession();
    set("test/SET_QUEUE", { elements: [{ uid: "last", mediaItemId: "101" }] });
    set("test/SET_PLAYBACK", { playbackState: "PLAYING", latestCurrentTime: 178, latestCurrentTimeSyncTimestamp: Date.now() });
    await sleep(STORE_EVENT_SETTLE_MS * 3);
    events.length = 0;

    set("test/SET_QUEUE", { elements: [{ uid: "picked", mediaItemId: "202" }] });
    set("test/SET_PLAYBACK", { playbackState: "PLAYING", latestCurrentTime: 0, latestCurrentTimeSyncTimestamp: Date.now() });
    await sleep(STORE_EVENT_SETTLE_MS * 3);
    assert.equal(events.filter(event => event.type === "OwnAutoplay").length, 0);
    assert.ok(operations(events).length > 0, "the user's pick is shared");
});

test("Switching autoplay in Attune switches TIDAL's own, and it's reported like a press", async () => {
    const { bridge, store, events } = await loadAdapter();
    await bridge.prepareForSession();
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    await bridge.setAutoplay(false);
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    assert.equal(store.getState().settings.autoPlay, false);
    assert.deepEqual(events.filter(event => event.type === "Autoplay").map(event => ({ ...event.data })), [{ enabled: false }]);
});

test("A playlist the user starts replaces songs TIDAL keeps from the session's queue", async () => {
    // Verified live (2026-12-31): a song someone else had added stayed right
    // behind the new list's first song ("priority_keep").
    const { bridge, store, events } = await loadAdapter();
    await bridge.prepareForSession();
    await sleep(STORE_EVENT_SETTLE_MS * 2);
    await bridge.applyOperation({ type: "queue.insert", entry: { entryId: "friend", track: thirdTrack }, index: 1 });
    await sleep(1_500);
    const kept = store.getState().playQueue.elements[store.getState().playQueue.currentIndex + 1];
    assert.equal(kept.mediaItemId, "303");
    events.length = 0;

    const play = (...uids) => store.dispatch({ type: "test/SET_QUEUE", payload: {
        elements: uids.map(uid => uid === "kept" ? kept : { uid, mediaItemId: uid.split("-")[1] }),
    } });
    play("new-202", "kept", "new-101");
    await sleep(STORE_EVENT_SETTLE_MS * 4);
    let ops = operations(events).map(event => event.data);
    assert.deepEqual(ops.map(op => op.type).filter(type => type.startsWith("queue.")), ["queue.replace"], JSON.stringify(ops));
    assert.equal(ops[0].entries.length, 2);
    assert.deepEqual(entryIds(bridge.getState()), Array.from(ops[0].entries, entry => entry.entryId));

    // A song played on its own keeps what was added behind it.
    play("start-101", "kept");
    await sleep(STORE_EVENT_SETTLE_MS * 4);
    events.length = 0;
    play("single-202", "kept");
    await sleep(STORE_EVENT_SETTLE_MS * 4);
    ops = operations(events).map(event => event.data);
    assert.equal(ops[0].entries.length, 2);
    assert.equal(ops[0].entries[1].track.title, "Third Track");
});

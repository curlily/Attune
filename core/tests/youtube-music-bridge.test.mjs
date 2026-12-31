import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import test from "node:test";

const adapterPath = new URL("../src/adapters/youtube_music.js", import.meta.url);
const matcherPath = new URL("../src/adapters/matcher.js", import.meta.url);

// Songs the mock YouTube Music knows, by video ID.
const CATALOG = {
    cur: { title: "Current Song", artists: ["Artist One"], album: "First Album", length: "3:00" },
    a: { title: "Song A", artists: ["Artist A"], album: "Album A", length: "3:00" },
    b: { title: "Song B", artists: ["Artist B", "Guest"], album: "Album B", length: "4:05" },
    c: { title: "Song C", artists: ["Artist C"], album: "Album C", length: "3:00" },
    // A music video: its byline has no links.
    video: { title: "Video Song", artists: ["Band X", "Band Y"], album: null, length: "2:30", plain: true },
    // Named without Spotify's remaster tags, or credited to a band name.
    hotel: { title: "Hotel California", artists: ["Eagles"], album: "Legacy", length: "6:32" },
    lotta: { title: "Whole Lotta Love (Remaster)", artists: ["Led Zeppelin"], album: "Led Zeppelin II", length: "5:35" },
    purple: { title: "Purple Rain", artists: ["Prince & The Revolution"], album: "Purple Rain", length: "8:42" },
    // Verified live (2026-11-15): a radio is mostly music videos, named
    // "… (Official Video)"; the song search finds only the songs.
    omv: { title: "Blinding Lights (Official Video)", artists: ["The Weeknd"], album: null, length: "4:23", plain: true, videoType: "MUSIC_VIDEO_TYPE_OMV" },
    lights: { title: "Blinding Lights", artists: ["The Weeknd"], album: "After Hours", length: "3:22" },
    // The song has a subtitle its video doesn't.
    sunflower: { title: "Sunflower (Spider-Man: Into the Spider-Verse)", artists: ["Post Malone", "Swae Lee"], album: "Spider-Man", length: "2:39" },
    // Searching with the apostrophe finds only covers.
    dont: { title: "Don't Start Now", artists: ["Dua Lipa"], album: "Future Nostalgia", length: "3:03", hiddenByApostrophe: true },
    // A music video no song goes with.
    lonely: { title: "Lonely Clip (Official Video)", artists: ["Nobody Known"], album: null, length: "3:10", plain: true, videoType: "MUSIC_VIDEO_TYPE_OMV" },
};
const PLAYER = { UNSTARTED: -1, ENDED: 0, PLAYING: 1, PAUSED: 2, BUFFERING: 3 };

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

function byline(song) {
    if (song.plain) return { runs: [{ text: `${song.artists.join(" & ")} • 2.1B views` }] };
    const link = pageType => ({
        browseEndpoint: { browseEndpointContextSupportedConfigs: { browseEndpointContextMusicConfig: { pageType } } },
    });
    const runs = [];
    song.artists.forEach((name, index) => {
        if (index) runs.push({ text: " & " });
        runs.push({ text: name, navigationEndpoint: link("MUSIC_PAGE_TYPE_ARTIST") });
    });
    runs.push({ text: " • " }, { text: song.album, navigationEndpoint: link("MUSIC_PAGE_TYPE_ALBUM") });
    runs.push({ text: " • " }, { text: "2019" });
    return { runs };
}

/** A queue item as `music/get_queue` returns it (no queue number yet). */
function queueItem(videoId) {
    const song = CATALOG[videoId];
    return {
        playlistPanelVideoRenderer: {
            title: { runs: [{ text: song.title }] },
            longBylineText: byline(song),
            lengthText: { runs: [{ text: song.length }] },
            videoId,
            selected: false,
            navigationEndpoint: {
                watchEndpoint: {
                    videoId,
                    watchEndpointMusicSupportedConfigs: {
                        watchEndpointMusicConfig: { musicVideoType: song.videoType ?? "MUSIC_VIDEO_TYPE_ATV" },
                    },
                },
            },
            thumbnail: { thumbnails: [{ url: `https://img.example/${videoId}.jpg` }] },
        },
    };
}

const numberOf = item => item.playlistPanelVideoRenderer.navigationEndpoint.watchEndpoint.index;

/**
 * A model of YouTube Music as observed live:
 * - the queue lives in a store, and the player follows it,
 * - queue numbers start again from 0 after a clear,
 * - `selectedItemIndex` is left behind when the queue is replaced,
 * - selecting an item always starts it from 0, playing,
 * - at the end of the queue the player just stops (autoplay off),
 * - starting a song turns autoplay on unless the user chose the setting.
 */
function createYouTubeMusic() {
    const listeners = new Set();
    const actions = [];
    const requests = [];
    const calls = [];
    let state = {
        queue: {
            items: [],
            selectedItemIndex: 0,
            nextQueueItemId: 0,
            autoplay: true,
            hasUserChangedDefaultAutoplayMode: false,
            repeatMode: "NONE",
        },
        player: { adPlaying: false, isPlaying: false },
    };
    const player = { videoId: null, state: PLAYER.UNSTARTED, positionMs: 0, since: Date.now() };
    // The player's <video> element: its events don't bubble, so the page
    // sees them only when listening on the way down (capture).
    const mediaListeners = new Map();
    const media = {
        addEventListener(type, listener) {
            if (!mediaListeners.has(type)) mediaListeners.set(type, new Set());
            mediaListeners.get(type).add(listener);
        },
        removeEventListener(type, listener) {
            mediaListeners.get(type)?.delete(listener);
        },
        fire(type) {
            for (const listener of [...(mediaListeners.get(type) ?? [])]) listener({ type });
        },
        listenerCount: () => [...mediaListeners.values()].reduce((sum, set) => sum + set.size, 0),
    };

    const numbered = (items, from) => items.map((item, offset) => {
        const copy = structuredClone(item);
        copy.playlistPanelVideoRenderer.navigationEndpoint.watchEndpoint.index = from + offset;
        return copy;
    });
    const select = (items, index) => items.map((item, position) => ({
        playlistPanelVideoRenderer: { ...item.playlistPanelVideoRenderer, selected: position === index },
    }));

    function reduce(queue, { type, payload }) {
        switch (type) {
            case "CLEAR":
                // The real reducer leaves `selectedItemIndex` as it was.
                return { ...queue, items: [], nextQueueItemId: 0 };
            case "ADD_ITEMS": {
                const added = payload.shouldAssignIds ? numbered(payload.items, payload.nextQueueItemId) : payload.items;
                const items = [...queue.items];
                items.splice(payload.index, 0, ...added);
                return { ...queue, items, nextQueueItemId: queue.nextQueueItemId + payload.items.length };
            }
            case "UPDATE_ITEMS": {
                const added = payload.shouldAssignIds ? numbered(payload.items, payload.nextQueueItemId) : payload.items;
                return {
                    ...queue,
                    items: [...queue.items.slice(0, payload.currentIndex + 1), ...added],
                    nextQueueItemId: queue.nextQueueItemId + payload.items.length,
                };
            }
            case "MOVE_ITEM": {
                const items = [...queue.items];
                const [moved] = items.splice(payload.fromIndex, 1);
                items.splice(payload.toIndex, 0, moved);
                return { ...queue, items };
            }
            case "REMOVE_ITEM":
                return { ...queue, items: queue.items.filter((_, index) => index !== payload) };
            case "SET_INDEX":
                return { ...queue, items: select(queue.items, payload), selectedItemIndex: payload };
            case "SET_AUTOPLAY_ENABLED":
                return { ...queue, autoplay: payload };
            case "HAS_USER_CHANGED_DEFAULT_AUTOPLAY_MODE":
                return { ...queue, hasUserChangedDefaultAutoplayMode: payload };
            case "SET_REPEAT":
                return { ...queue, repeatMode: payload };
            default:
                return queue;
        }
    }

    const store = {
        getState: () => state,
        dispatch(action) {
            actions.push(action.type);
            let player_ = state.player;
            if (action.type === "SET_AD_PLAYING") player_ = { ...player_, adPlaying: action.payload };
            if (action.type === "SET_IS_PLAYING") player_ = { ...player_, isPlaying: action.payload };
            state = { queue: reduce(state.queue, action), player: player_ };
            for (const listener of [...listeners]) listener();
        },
        subscribe(listener) {
            listeners.add(listener);
            return () => listeners.delete(listener);
        },
    };

    const currentIndex = () => state.queue.items.findIndex(item => item.playlistPanelVideoRenderer.selected);
    const position = () =>
        player.positionMs + (player.state === PLAYER.PLAYING ? Date.now() - player.since : 0);
    function setPlayer(change) {
        player.positionMs = position();
        player.since = Date.now();
        Object.assign(player, change);
        store.dispatch({ type: "SET_IS_PLAYING", payload: player.state === PLAYER.PLAYING });
    }
    /** The player loads the selected item a moment later, from 0, playing. */
    function loadSelected() {
        const item = state.queue.items[currentIndex()];
        setPlayer({ state: PLAYER.UNSTARTED });
        setTimeout(() => {
            setPlayer({ videoId: item.playlistPanelVideoRenderer.videoId, state: PLAYER.PLAYING, positionMs: 0 });
            // The app does this after loading a song.
            if (!state.queue.hasUserChangedDefaultAutoplayMode) {
                store.dispatch({ type: "SET_AUTOPLAY_ENABLED", payload: true });
            }
        }, 10);
    }

    const queueService = {
        getCurrentItemIndex: () => Math.max(0, currentIndex()),
        selectQueueItem(item) {
            const index = state.queue.items.findIndex(candidate => numberOf(candidate) === numberOf(item));
            if (index < 0) throw new Error("Attempted to select item that is not in queue.");
            calls.push(`select:${item.playlistPanelVideoRenderer.videoId}`);
            store.dispatch({ type: "SET_INDEX", payload: index });
            loadSelected();
        },
    };

    const playerApi = {
        getPlayerState: () => player.state,
        getCurrentTime: () => position() / 1000,
        getDuration: () => 180,
        getVideoData: () => ({ video_id: player.videoId }),
        playVideo() {
            calls.push("play");
            if (state.player.adPlaying) store.dispatch({ type: "SET_IS_PLAYING", payload: true });
            else setPlayer({ state: PLAYER.PLAYING });
        },
        pauseVideo() {
            calls.push("pause");
            if (state.player.adPlaying) store.dispatch({ type: "SET_IS_PLAYING", payload: false });
            else setPlayer({ state: PLAYER.PAUSED });
        },
        seekTo(seconds) {
            calls.push(`seek:${Math.round(seconds)}`);
            setPlayer({ positionMs: seconds * 1000 });
            media.fire("seeked");
        },
    };

    // What the "Songs" search finds, with or without the account.
    async function search(query) {
        const rows = Object.entries(CATALOG)
            // Like the real search, the title without a trailing "(…)" is
            // enough, apostrophes or not. The "Songs" filter leaves videos out.
            .filter(([, song]) => !song.videoType)
            .filter(([, song]) => !(song.hiddenByApostrophe && /['’]/.test(query)))
            .filter(([, song]) => query.replace(/['’]/g, "")
                .includes(song.title.replace(/\s*\([^)]*\)$/, "").replace(/['’]/g, "")))
            .map(([videoId, song]) => ({
                musicResponsiveListItemRenderer: {
                    playlistItemData: { videoId },
                    flexColumns: [
                        { musicResponsiveListItemFlexColumnRenderer: { text: { runs: [{ text: song.title }] } } },
                        {
                            musicResponsiveListItemFlexColumnRenderer: {
                                text: { runs: [...byline(song).runs, { text: " • " }, { text: song.length }] },
                            },
                        },
                    ],
                },
            }));
        return { contents: { sectionListRenderer: { contents: [{ musicShelfRenderer: { contents: rows } }] } } };
    }

    // The page's own `fetch`: YouTube's API without the account's header.
    async function pageFetch(url, { headers, body }) {
        assert.match(url, /^\/youtubei\/v1\/search\?/);
        assert.ok(!Object.keys(headers).some(name => /^authorization$/i.test(name)), "asked without the account");
        const { query, context } = JSON.parse(body);
        assert.equal(context.client.clientName, "WEB_REMIX");
        requests.push(`search:${query}`);
        const found = await page.search(query, { signedIn: false });
        if (found.status) return { ok: false, status: found.status };
        return { ok: true, status: 200, json: async () => found };
    }

    const network = {
        async fetch(path, params) {
            if (path === "/next") {
                // A song's radio: the song first, then what follows it,
                // deep inside the watch page's tabs.
                requests.push(`radio:${params.playlistId}`);
                const ids = [params.videoId, "purple", "lights"];
                return {
                    contents: { singleColumnMusicWatchNextResultsRenderer: { tabbedRenderer: { watchNextTabbedResultsRenderer: {
                        tabs: [{ tabRenderer: { content: { musicQueueRenderer: { content: { playlistPanelRenderer: {
                            contents: ids.map(queueItem),
                        } } } } } }],
                    } } } },
                };
            }
            if (path === "/search") {
                requests.push(`account search:${params.query}`);
                return page.search(params.query, { signedIn: true });
            }
            requests.push(`queue:${params.videoIds.join(",")}`);
            if (path === "/music/get_queue") {
                return { queueDatas: params.videoIds.filter(id => CATALOG[id]).map(id => ({ content: queueItem(id) })) };
            }
            throw new Error(`Unexpected request ${path}`);
        },
    };

    const page = {
        store,
        queueService,
        playerApi,
        network,
        search,
        fetch: pageFetch,
        signedIn: true,
        actions,
        requests,
        calls,
        player,
        /** What the user does in the page: replace the queue and play. */
        userPlays(...videoIds) {
            store.dispatch({ type: "CLEAR" });
            store.dispatch({
                type: "ADD_ITEMS",
                payload: { items: videoIds.map(queueItem), index: 0, shouldAssignIds: true, nextQueueItemId: 0 },
            });
            queueService.selectQueueItem(state.queue.items[0]);
        },
        userQueues(videoId, index = state.queue.items.length) {
            store.dispatch({
                type: "ADD_ITEMS",
                payload: { items: [queueItem(videoId)], index, shouldAssignIds: true, nextQueueItemId: state.queue.nextQueueItemId },
            });
        },
        /** The current song plays to its end. */
        songEnds() {
            const next = currentIndex() + 1;
            if (next < state.queue.items.length) {
                store.dispatch({ type: "SET_INDEX", payload: next });
                loadSelected();
            } else {
                setPlayer({ state: PLAYER.ENDED, positionMs: 180_000 });
            }
        },
        setPlayer,
        media,
        /** The user seeks in the page: only the <video> notices. */
        userSeeks(positionMs) {
            player.positionMs = positionMs;
            player.since = Date.now();
            media.fire("seeked");
        },
        adBreak(active) {
            store.dispatch({ type: "SET_AD_PLAYING", payload: active });
            store.dispatch({ type: "SET_IS_PLAYING", payload: active });
        },
    };

    // Start as a page that already played one song and is on its second.
    store.dispatch({
        type: "ADD_ITEMS",
        payload: { items: [queueItem("a"), queueItem("cur")], index: 0, shouldAssignIds: true, nextQueueItemId: 0 },
    });
    store.dispatch({ type: "SET_INDEX", payload: 1 });
    Object.assign(player, { videoId: "cur", state: PLAYER.PLAYING, positionMs: 1_000, since: Date.now() });
    actions.length = 0;
    calls.length = 0;
    return page;
}

// Verified live (TIDAL): while a Chromium page is hidden and silent, its
// timers run once a second.
const backgroundSetTimeout = (callback, ms, ...args) => setTimeout(callback, Math.max(1_000, ms ?? 0), ...args);

async function loadAdapter(setup, { pageSetTimeout = setTimeout, pageSetInterval = setInterval } = {}) {
    const page = createYouTubeMusic();
    setup?.(page);
    const events = [];
    let randomId = 0;

    const elements = {
        "ytmusic-app": { inst: { networkManager: page.network } },
        "ytmusic-player-bar": { inst: { store: page.store, queue: page.queueService, playerApi: page.playerApi } },
    };
    const context = vm.createContext({
        window: {
            addEventListener: page.media.addEventListener,
            removeEventListener: page.media.removeEventListener,
            localStorage: page.localStorage,
            ytcfg: {
                get: name => ({
                    INNERTUBE_CONTEXT: { client: { clientName: "WEB_REMIX", hl: "en" } },
                    LOGGED_IN: page.signedIn,
                })[name],
            },
        },
        fetch: (url, options) => page.fetch(url, options),
        structuredClone,
        document: { querySelector: selector => elements[selector] ?? null },
        performance: { now: () => Date.now() },
        crypto: { randomUUID: () => `generated-${++randomId}` },
        setTimeout: pageSetTimeout,
        clearTimeout,
        setInterval: pageSetInterval,
        clearInterval,
        console: { info() {}, log() {}, warn() {}, error() {} },
    });
    context.window.__jamEvent = payload => events.push(JSON.parse(payload));

    // The shared matcher goes ahead, as Attune injects it.
    const source = `${await readFile(matcherPath, "utf8")}\n;\n${await readFile(adapterPath, "utf8")}`;
    const script = new vm.Script(source, { filename: fileURLToPath(adapterPath) });
    const bridge = await script.runInContext(context);
    return { bridge, page, events, window: context.window };
}

const entry = (entryId, videoId, extra = {}) => ({
    entryId,
    track: { title: CATALOG[videoId].title, artists: [CATALOG[videoId].artists[0]], ...extra },
});
const ghost = entryId => ({ entryId, track: { title: "Ghost Song", artists: ["Nobody"] } });

function playback(isPlaying = true, positionMs = 0) {
    return { isPlaying, positionMs, positionCapturedAtMs: Date.now() };
}

const entryIds = state => Array.from(state.queue, item => item.entryId);
const operations = events => events.filter(event => event.type === "Operation").map(event => event.data);
// Local changes are reported after a debounce, seeks at the next poll.
const settle = () => sleep(800);

async function loadSession(bridge, videoIds = ["a", "b", "c"], play = playback()) {
    return bridge.applySnapshot({
        queue: videoIds.map(id => entry(`session-${id}`, id)),
        currentEntryId: `session-${videoIds[0]}`,
        playback: play,
    });
}

async function withAdapter(setup, run, options) {
    const loaded = await loadAdapter(typeof setup === "function" && run ? setup : undefined, options);
    try {
        await (run ?? setup)(loaded);
    } finally {
        // Stops the adapter's timers so the test process can exit.
        await loaded.bridge.dispose();
    }
}

test("YouTube Music adapter exposes the shared bridge API", () => withAdapter(async ({ bridge, events, window }) => {
    assert.equal(bridge.version, 1);
    assert.equal(window.__ATTUNE_BRIDGE_V1__, bridge);
    assert.ok(events.some(event => event.type === "Ready"));

    const state = bridge.getState();
    assert.equal(state.queue.length, 1, "the song that already played is history");
    assert.deepEqual({ ...state.queue[0].track, artists: [...state.queue[0].track.artists] }, {
        title: "Current Song",
        artists: ["Artist One"],
        isrc: null,
        album: "First Album",
        durationMs: 180_000,
        coverUrl: "https://img.example/cur.jpg",
        provider: "YoutubeMusic",
        providerTrackId: "cur",
    });
    assert.equal(state.currentEntryId, state.queue[0].entryId);
    assert.equal(state.playback.isPlaying, true);

    const outcome = await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.equal(bridge.getState().playback.isPlaying, false);
}));

test("YouTube Music reads artists from a byline with and without links", () => withAdapter(async ({ bridge, page }) => {
    page.userPlays("b", "video");
    await sleep(50);
    const [song, video] = bridge.getState().queue;
    assert.deepEqual([...song.track.artists], ["Artist B", "Guest"]);
    assert.equal(song.track.album, "Album B");
    assert.equal(song.track.durationMs, 245_000);
    assert.deepEqual([...video.track.artists], ["Band X", "Band Y"]);
    assert.equal(video.track.album, null);
}));

test("YouTube Music still finds the current song after the user replaced the queue", () => withAdapter(async ({ bridge, page }) => {
    // The page keeps its old selected index (here 1) for a queue of one.
    page.userPlays("b");
    await sleep(50);
    assert.equal(page.store.getState().queue.selectedItemIndex, 0);
    page.store.getState().queue.selectedItemIndex = 6;

    const state = bridge.getState();
    assert.equal(state.queue.length, 1);
    assert.equal(state.queue[0].track.title, "Song B");
}));

test("YouTube Music skips upcoming tracks it cannot find and reports them", () => withAdapter(async ({ bridge, page }) => {
    const outcome = await bridge.applySnapshot({
        queue: [entry("session-a", "a"), ghost("session-ghost"), entry("session-b", "b")],
        currentEntryId: "session-a",
        playback: playback(),
    });

    assert.deepEqual([...outcome.unavailableEntryIds], ["session-ghost"]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b"]);
    assert.deepEqual(page.calls.filter(call => call.startsWith("select")), ["select:a"]);
}));

test("A refused search is tried again, and one that stays refused costs only its song", () => withAdapter(async ({ bridge, page }) => {
    // Seen live: one refused search (an object, not an Error) failed a
    // whole 216-song list and stopped YouTube Music following the session.
    const search = page.search;
    let refusals = 0;
    let refusedA = false;
    page.search = async (query, { signedIn }) => {
        if (!signedIn) return { status: 429 };
        if (query.includes(CATALOG.b.title)) {
            refusals += 1;
            throw { error: "refused", status: 429 };
        }
        if (query.includes(CATALOG.a.title) && !refusedA) {
            refusedA = true;
            throw { error: "refused once", status: 429 };
        }
        return search(query);
    };
    const outcome = await bridge.applySnapshot({
        queue: [entry("session-a", "a"), entry("session-b", "b"), entry("session-c", "c")],
        currentEntryId: "session-a",
        playback: playback(),
    });
    assert.deepEqual([...outcome.unavailableEntryIds], ["session-b"]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-c"]);
    assert.ok(refusedA, "A's search was refused once and found it after");
    assert.ok(refusals >= 3, `B's search was tried ${refusals} times`);
}));

test("Songs are searched without the account, which leaves originals out", () => withAdapter(async ({ bridge, page }) => {
    // Verified live: signed in, the search listed only covers.
    const search = page.search;
    page.search = async (query, { signedIn }) => (signedIn ? { contents: {} } : search(query));
    await loadSession(bridge, ["a", "b"]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b"]);
    assert.deepEqual(page.requests.filter(request => request.startsWith("account")), [], "one search per song");
}));

test("A song only the account's search has is still found", () => withAdapter(async ({ bridge, page }) => {
    const search = page.search;
    page.search = async (query, { signedIn }) => (signedIn ? search(query) : { contents: {} });
    await loadSession(bridge, ["a", "b"]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b"]);
}));

test("Signed out, a song that isn't found is searched for once", () => withAdapter(async ({ bridge, page }) => {
    page.signedIn = false;
    const outcome = await bridge.applySnapshot({
        queue: [entry("session-a", "a"), ghost("session-ghost")],
        currentEntryId: "session-a",
        playback: playback(),
    });
    assert.deepEqual([...outcome.unavailableEntryIds], ["session-ghost"]);
    assert.deepEqual(page.requests.filter(request => request.startsWith("account")), []);
}));

test("YouTube Music rejects an unplayable current track and changes nothing", () => withAdapter(async ({ bridge, page }) => {
    await assert.rejects(
        bridge.applySnapshot({
            queue: [ghost("session-ghost"), entry("session-a", "a")],
            currentEntryId: "session-ghost",
            playback: playback(),
        }),
        error => {
            assert.equal(error.code, "trackUnavailable");
            assert.deepEqual([...error.details.entryIds], ["session-ghost"]);
            assert.match(error.message, /No matching YouTube Music song found for "Ghost Song"/);
            return true;
        },
    );
    assert.deepEqual(page.actions, [], "the queue must not be touched");
    assert.deepEqual(
        page.requests,
        ["search:Ghost Song Nobody", "account search:Ghost Song Nobody"],
        "looked up both ways, and the rest isn't",
    );
}));

test("Joining a paused session ends up paused at the session's position", () => withAdapter(async ({ bridge, page, events }) => {
    // The page can only start a song playing from 0; the adapter corrects it.
    await loadSession(bridge, ["a", "b"], playback(false, 42_000));

    const state = bridge.getState();
    assert.equal(state.playback.isPlaying, false);
    assert.ok(Math.abs(state.playback.positionMs - 42_000) < 500, `position ${state.playback.positionMs}`);
    assert.equal(page.player.videoId, "a");
    await settle();
    assert.deepEqual(operations(events), []);
}));

test("Queue edits keep the current track playing", () => withAdapter(async ({ bridge, page }) => {
    await loadSession(bridge);
    page.actions.length = 0;
    page.calls.length = 0;
    page.requests.length = 0;

    await bridge.applyOperation({ type: "queue.insert", index: 1, entry: entry("session-new", "cur") });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-new", "session-b", "session-c"]);

    await bridge.applyOperation({ type: "queue.move", entryId: "session-c", toIndex: 1 });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-c", "session-new", "session-b"]);

    await bridge.applyOperation({ type: "queue.remove", entryId: "session-new" });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-c", "session-b"]);

    await bridge.applyOperation({
        type: "queue.replace",
        currentEntryId: "session-a",
        entries: [entry("session-a", "a"), entry("session-b", "b")],
    });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b"]);

    assert.deepEqual([...new Set(page.actions.filter(type => !type.startsWith("SET_")))], ["UPDATE_ITEMS"]);
    assert.deepEqual(page.calls, [], "the player was never touched");
    assert.deepEqual(page.requests, ["search:Current Song Artist One", "queue:cur"], "queued songs aren't looked up again");
    assert.equal(page.player.videoId, "a");
}));

test("The same song twice gets two entries", () => withAdapter(async ({ bridge }) => {
    await bridge.applySnapshot({
        queue: [entry("first", "a"), entry("second", "a"), entry("third", "a")],
        currentEntryId: "first",
        playback: playback(),
    });
    assert.deepEqual(entryIds(bridge.getState()), ["first", "second", "third"]);
}));

test("Advancing selects the next item; an advance the page already made is left alone", () => withAdapter(async ({ bridge, page }) => {
    await loadSession(bridge);
    page.calls.length = 0;

    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true });
    assert.deepEqual(page.calls, ["select:b"]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-b", "session-c"]);

    // Every client reports the same song end.
    page.calls.length = 0;
    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 200, isPlaying: true });
    assert.deepEqual(page.calls, []);
}));

test("An empty session queue clears the page's queue", () => withAdapter(async ({ bridge }) => {
    await bridge.applySnapshot({ queue: [], currentEntryId: null, playback: playback(false) });

    const state = bridge.getState();
    assert.deepEqual([...state.queue], []);
    assert.equal(state.currentEntryId, null);
    assert.equal(state.playback.isPlaying, false);
}));

test("A pause or play pressed in YouTube Music around someone else's change is shared", () => withAdapter(async ({ bridge, page, events }) => {
    // Seen live (2026-12-30) in Spotify, Deezer, SoundCloud and YouTube
    // Music: a pause just before someone's seek was lost.
    const seek = { type: "playback.seek", entryId: "session-a", positionMs: 60_000 };
    const press = playing => (playing ? page.setPlayer({ state: PLAYER.PLAYING }) : page.setPlayer({ state: PLAYER.PAUSED }));
    for (const [playing, operation, afterMs] of [
        [true, seek, -80], [true, seek, 150], [false, seek, -80],
        [true, { type: "queue.remove", entryId: "session-c" }, -80],
        // Pressed again right after someone else's pause.
        [true, { type: "playback.setPlaying", isPlaying: false }, 150],
    ]) {
        await loadSession(bridge, ["a", "b", "c"], playback(playing, 5_000));
        await settle();
        events.length = 0;
        const pressed = operation.type === "playback.setPlaying" ? !operation.isPlaying : !playing;
        if (afterMs < 0) {
            press(pressed);
            await sleep(-afterMs);
            await bridge.applyOperation(operation);
        } else {
            await bridge.applyOperation(operation);
            await sleep(afterMs);
            press(pressed);
        }
        await sleep(1_300);
        const label = `${operation.type} ${afterMs} ms, ${pressed ? "play" : "pause"}`;
        assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: pressed }], label);
        assert.equal(bridge.getState().playback.isPlaying, pressed, label);
    }
    // The session's own aren't the user's.
    events.length = 0;
    for (const isPlaying of [true, false, true]) {
        await bridge.applyOperation({ type: "playback.setPlaying", isPlaying });
        await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 30_000 });
        await settle();
    }
    assert.deepEqual(operations(events), []);
}));

test("YouTube Music publishes local changes but not the effects of a remote apply", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 60_000 });
    await settle();
    assert.deepEqual(operations(events), []);

    // Positive control: the user resumes and seeks in the page.
    page.setPlayer({ state: PLAYER.PLAYING });
    await settle();
    page.setPlayer({ positionMs: 5_000 });
    await settle();
    const [resumed, sought] = operations(events);
    assert.deepEqual(resumed, { type: "playback.setPlaying", isPlaying: true });
    assert.equal(sought.type, "playback.seek");
    assert.equal(sought.entryId, "session-a");
    assert.ok(Math.abs(sought.positionMs - 5_000) < 1_000, `position ${sought.positionMs}`);
}));

test("The user's queue edits are published as small operations", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await settle();

    page.userQueues("cur");
    await settle();
    const [insert] = operations(events);
    assert.equal(insert.type, "queue.insert");
    assert.equal(insert.index, 3);
    assert.equal(insert.entry.track.title, "Current Song");

    events.length = 0;
    page.store.dispatch({ type: "REMOVE_ITEM", payload: 1 });
    await settle();
    assert.deepEqual(operations(events), [{ type: "queue.remove", entryId: "session-b" }]);

    events.length = 0;
    page.store.dispatch({ type: "MOVE_ITEM", payload: { fromIndex: 2, toIndex: 1 } });
    await settle();
    assert.deepEqual(operations(events), [{ type: "queue.move", entryId: "session-c", toIndex: 2 }]);
}));

test("A song end is an advance; the end of the queue is only a pause", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"]);
    await settle();

    page.songEnds();
    await settle();
    const [advance, ...rest] = operations(events);
    assert.equal(advance.type, "playback.advance");
    assert.equal(advance.targetEntryId, "session-b");
    assert.deepEqual(rest, []);

    events.length = 0;
    page.setPlayer({ positionMs: 179_000 });
    await settle();
    events.length = 0;
    page.songEnds();
    await settle();
    assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: false }]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-b"]);
}));

test("The user starting another song replaces the session queue", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await settle();

    page.userPlays("c");
    await settle();
    const [replace] = operations(events);
    assert.equal(replace.type, "queue.replace");
    assert.equal(replace.entries.length, 1);
    assert.equal(replace.entries[0].track.title, "Song C");
    assert.notEqual(replace.currentEntryId, "session-c", "a new occurrence, although its queue number was used before");
}));

test("A new list as long as the old one is shared too", () => withAdapter(async ({ bridge, page, events }) => {
    // Three songs after three: YouTube Music's numbers start again and end
    // on the same `nextQueueItemId`, so the restart isn't noticed.
    await loadSession(bridge, ["a", "b", "c"]);
    await settle();
    events.length = 0;

    page.userPlays("hotel", "purple", "lotta");
    await settle();
    const replace = operations(events).find(op => op.type === "queue.replace");
    assert.ok(replace, JSON.stringify(operations(events)));
    assert.deepEqual(replace.entries.map(entry => entry.track.title), ["Hotel California", "Purple Rain", "Whole Lotta Love (Remaster)"]);
    assert.ok(!replace.entries.some(entry => entry.entryId.startsWith("session-")), "new entries, not the old ones");
}));

test("Repeat is switched off for a session and put back; autoplay is left alone", () => withAdapter(page => {
    page.store.dispatch({ type: "SET_REPEAT", payload: "ALL" });
}, async ({ bridge, page, events }) => {
    const queue = () => page.store.getState().queue;

    const previous = await bridge.prepareForSession();
    assert.deepEqual({ ...previous }, { autoplay: true, repeatMode: "ALL" });
    assert.equal(queue().autoplay, true, "autoplay is only read");
    assert.equal(queue().hasUserChangedDefaultAutoplayMode, false);
    assert.equal(queue().repeatMode, "NONE");

    await loadSession(bridge);
    await settle();
    await bridge.restoreAfterSession(previous);
    assert.equal(queue().autoplay, true);
    assert.equal(queue().hasUserChangedDefaultAutoplayMode, false);
    assert.equal(queue().repeatMode, "ALL");
    assert.deepEqual(operations(events), []);
    // (Loading a song turns autoplay on by itself: that's the app's doing.)
    assert.ok(!page.actions.includes("HAS_USER_CHANGED_DEFAULT_AUTOPLAY_MODE"), "Attune didn't mark the setting as chosen");
}));

test("A repeat press during a session is reported, and the app's own repeat goes off again", () => withAdapter(async ({ bridge, page, events }) => {
    const queue = () => page.store.getState().queue;
    await bridge.prepareForSession();
    await loadSession(bridge);
    await settle();
    await settle();
    events.length = 0;

    page.store.dispatch({ type: "SET_REPEAT", payload: "ONE" });
    await settle();
    assert.deepEqual(operations(events), [{ type: "playback.setRepeat", mode: "one" }]);
    assert.equal(queue().repeatMode, "NONE");
}));

test("An advertisement is reported as an interruption, and changes wait for it", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await settle();
    const interruptions = () => events.filter(event => event.type === "Interruption").map(event => event.data.active);

    page.adBreak(true);
    await settle();
    assert.deepEqual(interruptions(), [true]);
    assert.equal(bridge.getState().playback.isPlaying, true, "the advertisement holds the track; nobody paused it");

    // Nothing the page does during the advertisement is the user's doing.
    page.setPlayer({ positionMs: 90_000 });
    await settle();
    assert.deepEqual(operations(events), []);

    // A session change that arrives meanwhile is applied afterwards.
    let applied = false;
    const pending = bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 30_000 })
        .then(() => { applied = true; });
    await sleep(300);
    assert.equal(applied, false);

    page.adBreak(false);
    await pending;
    assert.ok(Math.abs(bridge.getState().playback.positionMs - 30_000) < 1_000);
    await settle();
    assert.deepEqual(interruptions(), [true, false]);
    assert.deepEqual(operations(events), []);
}));

test("An advertisement the session's pause stopped plays on, one the user paused doesn't", () => withAdapter(async ({ bridge, page }) => {
    const adPlays = () => page.store.getState().player.isPlaying;
    await loadSession(bridge);
    await bridge.prepareForSession();
    await settle();

    // Seen live: the session pauses as an advertisement begins.
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    page.adBreak(true);
    page.playerApi.pauseVideo();
    await sleep(1_500);
    assert.equal(adPlays(), true, "it can end");
    page.adBreak(false);
    await settle();

    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
    await sleep(1_500);
    page.adBreak(true);
    await settle();
    page.playerApi.pauseVideo();
    await sleep(2_500);
    assert.equal(adPlays(), false, "the user's pause stays");

    // A change that waits for it needs it to end.
    const pending = bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 30_000 });
    await sleep(1_500);
    assert.equal(adPlays(), true);
    page.adBreak(false);
    await pending;
}));

test("Settling after attaching pauses the page, also behind an advertisement", () => withAdapter(async ({ bridge, page, events }) => {
    page.adBreak(true);

    await bridge.settle({ pause: true });

    assert.equal(page.store.getState().player.isPlaying, false);
    assert.ok(page.calls.includes("pause"));
    assert.deepEqual(operations(events), []);
}));

test("Holds and waits follow the page, also while its timers run once a second", () => withAdapter(undefined, async ({ bridge, page, events }) => {
    let started = Date.now();
    await loadSession(bridge, ["a", "b"], playback(false, 42_000));
    const joinMs = Date.now() - started;
    started = Date.now();
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 60_000 });
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
    const editsMs = Date.now() - started;

    // The hold's stable period is one (throttled) timer; polling took a
    // second per check, about three seconds for this join.
    assert.ok(joinMs < 1_800, `paused join took ${joinMs} ms`);
    assert.ok(editsMs < 400, `seek and play took ${editsMs} ms`);
    assert.equal(page.player.videoId, "a");
    assert.equal(page.player.state, PLAYER.PLAYING);
    await sleep(1_300);
    assert.deepEqual(operations(events), []);
}, { pageSetTimeout: backgroundSetTimeout }));

test("A seek in the page is reported from the player's seeked event", () => withAdapter(undefined, async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await settle();

    page.userSeeks(90_000);
    await sleep(350);
    const [sought] = operations(events);
    assert.equal(sought?.type, "playback.seek");
    assert.ok(Math.abs(sought.positionMs - 90_000) < 1_000, `position ${sought.positionMs}`);

    await bridge.dispose();
    assert.equal(page.media.listenerCount(), 0, "no media listeners left behind");
// The 500 ms position poll is only a fallback: leave it out.
}, { pageSetInterval: () => 0 }));

test("Store changes that go on after a remote change aren't published as the user's", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await settle();

    // The page keeps changing for a while after an action, closer together
    // than the debounce, so the comparison only runs after the suppression
    // window. It must compare with what the change produced.
    const burst = setInterval(() => page.store.dispatch({ type: "TEST_UNRELATED_CHANGE" }), 100);
    try {
        await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
        await bridge.applyOperation({ type: "queue.remove", entryId: "session-c" });
        await sleep(1_200);
    } finally {
        clearInterval(burst);
    }
    await settle();
    assert.deepEqual(operations(events), []);

    // Positive control: the user resumes in the page.
    page.setPlayer({ state: PLAYER.PLAYING });
    await settle();
    assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: true }]);
}));

test("A new queue starts its current song before the rest is looked up", () => {
    let release;
    const held = new Promise(resolve => { release = resolve; });
    return withAdapter(page => {
        const search = page.search;
        page.search = async query => {
            if (!query.startsWith("Song A")) await held;
            return search(query);
        };
    }, async ({ bridge, page }) => {
        const loading = loadSession(bridge, ["a", "b", "c"]);
        const deadline = Date.now() + 3_000;
        while (!page.calls.includes("select:a") && Date.now() < deadline) await sleep(10);
        assert.ok(page.calls.includes("select:a"), "the current song started while the rest was still being looked up");
        release();
        await loading;
        assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b", "session-c"]);
    });
});

test("A replace with a new song starts it where the replace says (protocol 2)", () => withAdapter(async ({ bridge, page }) => {
    await loadSession(bridge, ["a", "b"]);

    await bridge.applyOperation({
        type: "queue.replace",
        entries: [entry("session-c", "c"), entry("session-a2", "a")],
        currentEntryId: "session-c",
        playback: { positionMs: 48_000, isPlaying: false },
    });

    const state = bridge.getState();
    assert.equal(page.player.videoId, "c");
    assert.equal(state.currentEntryId, "session-c");
    assert.equal(state.playback.isPlaying, false);
    assert.ok(Math.abs(state.playback.positionMs - 48_000) < 500, `position ${state.playback.positionMs}`);
}));

test("Remaster tags and a band credit still match the same recording", () => withAdapter(async ({ bridge }) => {
    // Verified live: 16 of 81 songs of a Spotify rock playlist went missing.
    const track = (title, artists) => ({ title, artists });
    const outcome = await bridge.applySnapshot({
        queue: [
            { entryId: "e-hotel", track: track("Hotel California - 2013 Remaster", ["Eagles"]) },
            { entryId: "e-lotta", track: track("Whole Lotta Love - 1990 Remaster", ["Led Zeppelin"]) },
            { entryId: "e-purple", track: track("Purple Rain", ["Prince"]) },
            // A live recording is a different one: no match.
            { entryId: "e-live", track: track("Hotel California - Live", ["Eagles"]) },
        ],
        currentEntryId: "e-hotel",
        playback: playback(),
    });
    assert.deepEqual([...outcome.unavailableEntryIds], ["e-live"]);
    assert.deepEqual(entryIds(bridge.getState()), ["e-hotel", "e-lotta", "e-purple"]);
}));

test("A music video is shared under its song's title, with its video ID", () => withAdapter(async ({ bridge, page }) => {
    page.userPlays("omv");
    await sleep(50);
    const [video] = bridge.getState().queue;
    assert.equal(video.track.title, "Blinding Lights");
    assert.equal(video.track.provider, "YoutubeMusic");
    assert.equal(video.track.providerTrackId, "omv");
}));

test("Songs behind music video titles, subtitles and apostrophes are found", () => withAdapter(async ({ bridge, page }) => {
    // Verified live: 24 of a 50-song radio weren't found by another
    // YouTube Music user. An older client shares the video's own title.
    const track = (title, artists) => ({ title, artists });
    const outcome = await bridge.applySnapshot({
        queue: [
            { entryId: "e-video", track: track("Blinding Lights (Official Video)", ["The Weeknd"]) },
            { entryId: "e-sub", track: track("Sunflower", ["Post Malone", "Swae Lee"]) },
            { entryId: "e-dont", track: track("Don't Start Now", ["Dua Lipa"]) },
            // Another version is still another recording.
            { entryId: "e-live", track: track("Sunflower (Live)", ["Post Malone"]) },
        ],
        currentEntryId: "e-video",
        playback: playback(),
    });
    assert.deepEqual([...outcome.unavailableEntryIds], ["e-live"]);
    const videoIds = page.store.getState().queue.items.map(item => item.playlistPanelVideoRenderer.videoId);
    assert.deepEqual(videoIds.slice(-3), ["lights", "sunflower", "dont"]);
}));

test("A song another YouTube Music user queued plays by its video ID, without a search", () => withAdapter(async ({ bridge, page }) => {
    page.requests.length = 0;
    const outcome = await bridge.applySnapshot({
        queue: [{
            entryId: "e-shared",
            // Metadata that wouldn't be found: the ID decides.
            track: { title: "Not In Any Search", artists: ["Nobody"], provider: "YoutubeMusic", providerTrackId: "omv" },
        }],
        currentEntryId: "e-shared",
        playback: playback(),
    });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.deepEqual(page.requests.filter(request => request.includes("search:")), []);
    assert.equal(page.store.getState().queue.items.at(-1).playlistPanelVideoRenderer.videoId, "omv");
}));

test("During a session, music videos the user plays are swapped for their songs before they are shared", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await bridge.prepareForSession();
    await settle();
    events.length = 0;

    // A radio: a music video (263 s for the 202 s song), a song, a video no song goes with.
    page.userPlays("omv", "a", "lonely");
    const playing = () => bridge.getState().queue.map(entry => `${entry.track.title} | ${entry.track.providerTrackId}`);
    // The adapter waits for the track to load (up to 3 s) before it looks.
    for (let waited = 0; waited < 8_000 && playing()[0] !== "Blinding Lights | lights"; waited += 100) await sleep(100);
    await settle();
    assert.deepEqual(playing(), ["Blinding Lights | lights", "Song A | a", "Lonely Clip | lonely"]);
    const published = operations(events);
    assert.ok(
        !JSON.stringify(published).includes('"providerTrackId":"omv"'),
        `the video itself was never shared: ${JSON.stringify(published)}`,
    );
    // The first song is shared as soon as it plays, without waiting for the
    // rest; the video that has no song follows once that is known.
    const [replace, ...later] = published.filter(op => op.type.startsWith("queue."));
    assert.equal(replace.type, "queue.replace");
    assert.deepEqual(replace.entries.map(entry => entry.track.providerTrackId), ["lights", "a"]);
    assert.deepEqual(later.map(op => [op.type, op.entry?.track.providerTrackId, op.index]), [["queue.insert", "lonely", 2]]);
}));

test("A music video that becomes the current song is held before it plays, and its song starts at once", () => {
    let release;
    const held = new Promise(resolve => { release = resolve; });
    return withAdapter(page => {
        const search = page.search;
        page.search = async query => {
            if (query.includes("Blinding")) await held;
            return search(query);
        };
    }, async ({ bridge, page, events }) => {
        await loadSession(bridge);
        await bridge.prepareForSession();
        await settle();
        events.length = 0;
        page.calls.length = 0;

        page.userPlays("omv", "a");
        // Held at once, while its song is still being looked up.
        await sleep(20);
        assert.ok(page.calls.includes("pause"), `paused right away: ${page.calls}`);
        assert.deepEqual(operations(events), [], "nothing shared yet");

        const released = Date.now();
        release();
        let replace;
        while (!replace && Date.now() - released < 3_000) {
            await sleep(10);
            replace = operations(events).find(op => op.type === "queue.replace");
        }
        assert.ok(replace, "shared");
        // Without waiting for the song to load (that took up to 3 s).
        assert.ok(Date.now() - released < 1_000, `shared after ${Date.now() - released} ms`);
        assert.equal(replace.entries[0].track.providerTrackId, "lights");
        assert.equal(bridge.getState().playback.isPlaying, true);
        assert.ok(page.calls.includes("select:lights"));
        assert.ok(!page.calls.includes("play"), "the video never played on");
    });
});

test("A music video without a song plays on after the lookup", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await bridge.prepareForSession();
    await settle();
    page.calls.length = 0;
    events.length = 0;

    page.userPlays("lonely");
    for (let waited = 0; waited < 3_000 && !operations(events).length; waited += 50) await sleep(50);
    assert.ok(page.calls.includes("pause") && page.calls.includes("play"), `${page.calls}`);
    const replace = operations(events).find(op => op.type === "queue.replace");
    assert.equal(replace.entries[0].track.providerTrackId, "lonely");
}));

test("Songs found for music videos are remembered across reloads", async () => {
    const storage = new Map();
    const localStorage = {
        getItem: key => storage.get(key) ?? null,
        setItem: (key, value) => storage.set(key, String(value)),
    };
    // Plays the video in a session; resolves to the searches it took.
    const playVideo = () => {
        let searches;
        return withAdapter(page => { page.localStorage = localStorage; }, async ({ bridge, page }) => {
            await loadSession(bridge);
            await bridge.prepareForSession();
            await settle();
            page.requests.length = 0;
            page.userPlays("omv");
            for (let waited = 0; waited < 3_000 && bridge.getState().queue[0]?.track.providerTrackId !== "lights"; waited += 50) {
                await sleep(50);
            }
            assert.equal(bridge.getState().queue[0].track.providerTrackId, "lights");
            searches = page.requests.filter(request => request.includes("search:"));
        }).then(() => searches);
    };
    assert.ok((await playVideo()).length > 0, "looked up the first time");
    assert.ok(storage.get("attune.songOfVideo")?.includes('["omv","lights"]'), [...storage.values()].join());
    assert.deepEqual(await playVideo(), [], "not again after a reload");
});

test("Music videos the session put in the queue are left as they are", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await bridge.applySnapshot({
        queue: [
            { entryId: "s-video", track: { title: "Blinding Lights", artists: ["The Weeknd"], provider: "YoutubeMusic", providerTrackId: "omv" } },
            entry("s-a", "a"),
        ],
        currentEntryId: "s-video",
        playback: playback(),
    });
    events.length = 0;
    await settle();
    await settle();
    assert.deepEqual(entryIds(bridge.getState()), ["s-video", "s-a"]);
    assert.equal(bridge.getState().queue[0].track.providerTrackId, "omv");
    assert.deepEqual(operations(events), []);
}));

test("Outside a session, music videos stay", () => withAdapter(async ({ bridge, page }) => {
    page.userPlays("omv");
    await settle();
    assert.equal(bridge.getState().queue[0].track.providerTrackId, "omv");
}));

// Verified live: a YouTube Music listener's player stuck loading published a
// seek to 0 every 3 s (BUFFERING_WAIT_MS), and TIDAL restarted the song each
// time. A position read while the track is on its way isn't a seek.
test("A player stuck buffering doesn't publish seeks", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b", "c"], playback(true, 30_000));
    await settle();

    page.setPlayer({ state: PLAYER.BUFFERING });
    await sleep(7_000); // two buffering waits
    page.setPlayer({ state: PLAYER.PLAYING }); // plays on from where it stalled
    await settle();
    assert.deepEqual(operations(events).filter(op => op.type === "playback.seek"), []);

    // Positive control: the user's seek, even with buffering after it.
    page.userSeeks(90_000);
    page.setPlayer({ state: PLAYER.BUFFERING });
    await sleep(3_500);
    page.setPlayer({ state: PLAYER.PLAYING });
    await settle();
    const seeks = operations(events).filter(op => op.type === "playback.seek");
    assert.equal(seeks.length, 1, JSON.stringify(seeks));
    assert.ok(Math.abs(seeks[0].positionMs - 90_000) < 1_500, `position ${seeks[0].positionMs}`);
}));

test("A player holding another video than the queue item doesn't publish seeks to 0", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b", "c"], playback(true, 30_000));
    await settle();

    // E.g. the video version of the song: the item's ID never shows up.
    page.setPlayer({ videoId: "other-version" });
    await sleep(7_000);
    assert.deepEqual(operations(events).filter(op => op.type === "playback.seek"), []);
}));

test("YouTube Music recommends the song's radio for autoplay, without the song itself", () => withAdapter(async ({ bridge, page, events }) => {
    const queueBefore = JSON.stringify(page.store.getState().queue.items);
    const tracks = await bridge.recommend({
        entryId: "seed",
        track: { title: "Whole Lotta Love", artists: ["Led Zeppelin"], provider: "YoutubeMusic", providerTrackId: "lotta" },
    });
    assert.deepEqual(Array.from(tracks, track => [track.title, track.providerTrackId, track.durationMs]), [
        ["Purple Rain", "purple", 522_000],
        ["Blinding Lights", "lights", 202_000],
    ]);
    assert.ok(page.requests.includes("radio:RDAMVMlotta"));
    assert.equal(JSON.stringify(page.store.getState().queue.items), queueBefore);
    assert.equal(events.filter(event => event.type === "Operation").length, 0);
}));

test("During a session the app's autoplay is only followed: its changes are reported", () => withAdapter(async ({ bridge, page, events }) => {
    const queue = () => page.store.getState().queue;
    const changes = () => events.filter(event => event.type === "Autoplay").map(event => ({ ...event.data }));
    await bridge.prepareForSession();
    await loadSession(bridge);
    await settle();

    page.store.dispatch({ type: "HAS_USER_CHANGED_DEFAULT_AUTOPLAY_MODE", payload: true });
    page.store.dispatch({ type: "SET_AUTOPLAY_ENABLED", payload: false });
    await settle();
    assert.deepEqual(changes(), [{ enabled: false }]);
    assert.equal(queue().autoplay, false, "the user's choice stays");

    page.store.dispatch({ type: "SET_AUTOPLAY_ENABLED", payload: true });
    await settle();
    assert.deepEqual(changes(), [{ enabled: false }, { enabled: true }]);
}));

test("The app's own autoplay song after the session's last is paused and not shared", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await loadSession(bridge, ["a"]);
    await settle();
    page.userSeeks(178_000);
    await settle();
    events.length = 0;
    page.calls.length = 0;

    // With autoplay on, the app moves on to a song from its autoplay list.
    page.userQueues("b");
    page.songEnds();
    await settle();
    assert.equal(events.filter(event => event.type === "OwnAutoplay").length, 1);
    assert.deepEqual(operations(events), [], "nothing reaches the session");
    assert.ok(page.calls.includes("pause"), "paused");
}));

test("Switching autoplay in Attune does what the app's own toggle does", () => withAdapter(async ({ bridge, page, events }) => {
    const queue = () => page.store.getState().queue;
    await bridge.prepareForSession();
    await loadSession(bridge);
    await settle();
    await bridge.setAutoplay(false);
    await settle();
    assert.equal(queue().autoplay, false);
    assert.equal(queue().hasUserChangedDefaultAutoplayMode, true, "chosen, so starting a song keeps it");
    assert.deepEqual(events.filter(event => event.type === "Autoplay").map(event => ({ ...event.data })), [{ enabled: false }]);
}));

const queueAndAds = events => events
    .filter(event => event.type === "Operation" || event.type === "Interruption")
    .map(event => event.data.type ?? event.data.active);

test("A playlist started into an advertisement is shared, as playing", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    await bridge.prepareForSession();
    await settle();
    events.length = 0;

    page.userPlays("b", "a", "cur");
    page.adBreak(true);
    // Loading: the page doesn't call it playing yet.
    page.store.dispatch({ type: "SET_IS_PLAYING", payload: false });
    await settle();
    assert.deepEqual(queueAndAds(events), ["queue.replace", true]);
    assert.deepEqual(operations(events)[0].entries.map(item => item.track.providerTrackId), ["b", "a", "cur"]);
    const { currentEntryId, playback: now } = bridge.getState();
    assert.equal(currentEntryId, operations(events)[0].currentEntryId);
    assert.equal(now.isPlaying, true);
    page.adBreak(false);
    await settle();
    assert.deepEqual(queueAndAds(events), ["queue.replace", true, false], "and only once");
}));

test("The rest of a list that arrives during an advertisement is shared before it is reported over", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await settle();
    events.length = 0;
    page.userPlays("b");
    page.adBreak(true);
    await settle();
    page.userQueues("lights");
    page.adBreak(false);
    await settle();
    assert.deepEqual(queueAndAds(events), ["queue.replace", true, "queue.insert", false]);
}));

test("What the page adds behind the session's song during an advertisement is not shared", () => withAdapter(async ({ bridge, page, events }) => {
    // Seen live: the rest of the page's own last list, music videos included.
    await loadSession(bridge);
    await bridge.prepareForSession();
    await settle();
    events.length = 0;
    page.adBreak(true);
    await settle();
    page.userQueues("lights");
    page.userQueues("omv");
    await settle();
    assert.deepEqual(queueAndAds(events), [true]);

    // The user's Next is, without those songs.
    page.songEnds();
    await settle();
    page.adBreak(false);
    await settle();
    // What comes after `false` is dropped: the session is being loaded again.
    const seen = queueAndAds(events);
    assert.deepEqual(seen.slice(0, seen.indexOf(false)), [true, "playback.advance"]);
}));

test("Joining behind an advertisement, the page's own queue is not shared", () => withAdapter(async ({ bridge, page, events }) => {
    page.adBreak(true);
    page.userPlays("omv", "a");
    await settle();
    await bridge.settle({ pause: true });
    await bridge.prepareForSession();
    await settle();
    events.length = 0;
    page.userQueues("lights");
    page.setPlayer({ positionMs: 2_000 });
    await settle();
    page.adBreak(false);
    await settle();
    const seen = queueAndAds(events);
    assert.equal(seen[0], false, `${seen}`);
}));

test("Music videos of a list started into an advertisement are swapped and shared before the rejoin", () => withAdapter(page => {
    const search = page.search;
    page.search = async query => {
        await sleep(1_500);
        return search(query);
    };
}, async ({ bridge, page, events }) => {
    await loadSession(bridge);
    await bridge.prepareForSession();
    await settle();
    events.length = 0;

    page.userPlays("b", "omv", "a");
    page.adBreak(true);
    await settle();
    page.adBreak(false);
    await sleep(3_500);
    const seen = queueAndAds(events);
    assert.deepEqual(seen, ["queue.replace", true, "queue.insert", false], "the songs first, the swapped video, then the rejoin");
    assert.equal(operations(events)[1].entry.track.providerTrackId, "lights");
}));

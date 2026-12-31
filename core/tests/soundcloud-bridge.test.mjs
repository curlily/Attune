import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import test from "node:test";

const adapterPath = new URL("../src/adapters/soundcloud.js", import.meta.url);
const matcherPath = new URL("../src/adapters/matcher.js", import.meta.url);

// Songs the mock SoundCloud knows, by a short key. `policy` decides what
// plays: ALLOW/MONETIZE play, SNIP is a Go+ preview (not playable on free),
// BLOCK is geo-blocked. `missingFromBatch` is found by search but never
// returned by trackBatch, so no Sound can be built for it.
const CATALOG = {
    cur: { id: 100, title: "Current Song", artist: "Artist One", album: "First Album", full: 180_000, isrc: "CUR000000001", policy: "ALLOW" },
    a: { id: 1, title: "Song A", artist: "Artist A", album: "Album A", full: 180_000, isrc: "AAA000000001", policy: "ALLOW" },
    b: { id: 2, title: "Song B", artist: "Artist B, Guest", album: "Album B", full: 245_000, isrc: "BBB000000001", policy: "MONETIZE" },
    c: { id: 3, title: "Song C", artist: "Artist C", album: "Album C", full: 180_000, isrc: "CCC000000001", policy: "ALLOW" },
    hotel: { id: 4, title: "Hotel California", artist: "Eagles", album: "Hotel California", full: 391_000, isrc: "USEE11300195", policy: "ALLOW" },
    snip: { id: 5, title: "Snip Song", artist: "Artist S", album: "Snippets", full: 200_000, isrc: "SNP000000001", policy: "SNIP" },
    broken: { id: 7, title: "Broken Song", artist: "Artist X", album: "X", full: 100_000, isrc: "XXX000000001", policy: "ALLOW", missingFromBatch: true },
};
const BY_ID = new Map(Object.values(CATALOG).map(song => [String(song.id), song]));
// Which songs each track's "related" list returns (recommend).
const RELATED = { 1: ["b", "c"] };

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

/** Give `target` Backbone-style on/off/trigger (a listener on "all" sees every event). */
function makeEmitter(target) {
    const listeners = new Map();
    target.on = (event, callback) => {
        if (!listeners.has(event)) listeners.set(event, new Set());
        listeners.get(event).add(callback);
        return target;
    };
    target.off = (event, callback) => {
        listeners.get(event)?.delete(callback);
        return target;
    };
    target.trigger = (event, ...args) => {
        for (const callback of [...(listeners.get(event) ?? [])]) callback(...args);
        for (const callback of [...(listeners.get("all") ?? [])]) callback(event, ...args);
        return target;
    };
    return target;
}

/** A SoundCloud track object, as its API returns it. */
function trackData(key) {
    const song = CATALOG[key];
    return {
        id: song.id,
        kind: "track",
        title: song.title,
        publisher_metadata: { artist: song.artist, album_title: song.album, isrc: song.isrc },
        user: { username: song.artist.split(", ")[0] },
        duration: song.policy === "SNIP" ? 30_000 : song.full,
        full_duration: song.full,
        policy: song.policy,
        streamable: true,
        artwork_url: `https://i1.sndcdn.com/artworks-${song.id}-large.jpg`,
        urn: `soundcloud:tracks:${song.id}`,
        media: { transcodings: [{ url: "https://api.soundcloud.com/media/x" }] },
        track_authorization: "token",
    };
}

/**
 * A model of SoundCloud's web player as observed live: a play manager whose
 * queue is a Backbone collection that keeps already-played items before
 * `currentIndex`; a Sound model that loads paused (seek works before play);
 * and an API client. The webpack `require` hook exposes them for discovery.
 */
function createSoundcloud() {
    const requests = [];
    const calls = [];
    const REPEAT = { none: "none", one: "one", all: "all" };

    class Sound {
        constructor(data) {
            this._data = data;
            this.id = data.id;
            this._player = null;
            this._positionMs = 0;
            this._since = Date.now();
            this._playing = false;
            this._buffering = false;
            this._everPlayed = false;
            makeEmitter(this);
        }
        get(key) {
            return this._data[key];
        }
        createPlayer() {
            this._player = {};
        }
        get player() {
            return this._player;
        }
        currentTime() {
            if (!this._player) return 0;
            return this._positionMs + (this._playing ? Date.now() - this._since : 0);
        }
        getMediaDuration() {
            return this._data.full_duration;
        }
        isPlaying() {
            return this._playing;
        }
        isActuallyPlaying() {
            return this._playing;
        }
        isBuffering() {
            return this._buffering;
        }
        // On a free account a SNIP is a 30 s preview and a BLOCK is blocked.
        isPlayable() {
            return this._data.policy !== "BLOCK" && this._data.policy !== "SNIP";
        }
        seek(ms) {
            this._positionMs = ms;
            this._since = Date.now();
            this.trigger("seeked");
            // To the very end counts as finishing, also paused (verified live).
            if (ms >= this.getMediaDuration()) this.trigger("finish");
        }
    }
    Sound.prototype.resource_type = "sound";

    const makeSound = key => new Sound(trackData(key));
    // As SoundCloud's `playSource` makes them for every song the user starts
    // from the page (verified live): not `explicit`, which only means "added
    // with Add to Next up".
    const makeItem = key => ({
        sound: makeSound(key),
        explicit: false,
        sourceInfo: { type: "single", resourceId: CATALOG[key].id, resourceType: "sound" },
        contextSnapshot: { restoreUrl: null, sourceInfo: {}, layoutInfo: { layoutName: "search", url: "search?q=x" } },
    });
    // A song of SoundCloud's own autoplay (verified live).
    const makeAutoplayItem = key => ({
        sound: makeSound(key),
        explicit: false,
        sourceInfo: { type: "recommender", queryUrn: "soundcloud:similarsounds:x", resourceType: "sound" },
        contextSnapshot: { restoreUrl: "/artist/song/recommended", sourceInfo: {} },
    });

    const pm = {
        currentIndex: -1,
        repeatMode: REPEAT.none,
        _states: { fallbackEnabled: true, shuffle: false, globalPlayLock: false },
    };
    makeEmitter(pm);

    const queue = makeEmitter({ items: [] });
    Object.defineProperty(queue, "length", { get: () => queue.items.length });
    queue.at = index => queue.items[index];
    queue.indexOf = item => queue.items.indexOf(item);
    queue.reset = models => {
        queue.items = models.slice();
        queue.trigger("reset");
    };
    queue.add = (models, options = {}) => {
        const added = Array.isArray(models) ? models : [models];
        const at = options.at ?? queue.items.length;
        queue.items.splice(at, 0, ...added);
        // The play manager keeps the cursor on the same song when items go
        // in before it (verified live).
        if (at <= pm.currentIndex) pm.currentIndex += added.length;
        queue.trigger("add");
    };
    queue.remove = model => {
        const index = queue.indexOf(model);
        if (index < 0) return;
        queue.items.splice(index, 1);
        if (index < pm.currentIndex) pm.currentIndex -= 1;
        queue.trigger("remove");
    };

    function activate(item, { pause = false } = {}) {
        const sound = item.sound;
        sound.createPlayer();
        sound._positionMs = 0;
        sound._since = Date.now();
        sound._playing = false;
        sound._buffering = false;
        pm.trigger("change:currentSound");
        if (!pause) pm.playCurrent();
    }

    pm.getQueue = () => queue;
    pm.getQueueState = () => ({ currentIndex: pm.currentIndex, repeatMode: pm.repeatMode });
    pm.getCurrentQueueItem = () => (pm.currentIndex >= 0 ? queue.items[pm.currentIndex] : null) ?? null;
    pm.getCurrentSound = () => pm.getCurrentQueueItem()?.sound ?? null;
    pm.enableAutoplay = () => {};
    pm.getState = key => pm._states[key];
    pm.toggleState = (key, value) => {
        pm._states[key] = Boolean(value);
        pm.trigger(`change:${key}`);
    };
    pm.setRepeatMode = mode => {
        pm.repeatMode = mode;
        pm.trigger("change:repeatMode");
    };
    pm.createExplicitQueueItem = (_source, sound) => ({ sound, explicit: true });
    pm.setCurrentItem = (item, options = {}) => {
        calls.push("setCurrentItem");
        const index = queue.indexOf(item);
        if (index < 0) return;
        pm.currentIndex = index;
        activate(item, { pause: options.pause === true });
    };
    pm.replaceQueue = (items, cursor, options = {}) => {
        // Verified live: it looks at the new current item's sound.
        const loaded = pm.getCurrentSound();
        if (loaded) void items[cursor].sound;
        calls.push(`replaceQueue:${items.map(item => item.sound.id).join(",")}`);
        queue.reset(items);
        pm.currentIndex = cursor;
        if (cursor >= 0 && items[cursor]) activate(items[cursor], { pause: options.pause === true });
        else pm.trigger("change:currentSound");
    };
    pm.playCurrent = () => {
        const sound = pm.getCurrentSound();
        if (!sound) return;
        sound._positionMs = sound.currentTime();
        sound._since = Date.now();
        sound._playing = true;
        sound._everPlayed = true;
        sound.trigger("play");
        pm.trigger("play");
    };
    pm.pauseCurrent = () => {
        const sound = pm.getCurrentSound();
        if (!sound) return;
        sound._positionMs = sound.currentTime();
        sound._playing = false;
        sound.trigger("pause");
        pm.trigger("pause");
    };

    const ads = {
        _active: false,
        isAdBreakActive: () => ads._active,
        getCurrentAdSound: () => null,
    };

    const api = {
        callEndpointByUrl() {
            return Promise.resolve({ body: {} });
        },
        callEndpoint(name, pathParams = {}, query = {}) {
            if (name === "me") {
                return Promise.resolve({ body: { consumer_subscription: { product: { id: "free" } } } });
            }
            if (name === "searchCategory") {
                requests.push(`search:${query.q}`);
                const term = String(query.q).toLowerCase();
                const collection = Object.keys(CATALOG)
                    .filter(key => term.includes(CATALOG[key].title.toLowerCase()))
                    .map(trackData);
                return Promise.resolve({ body: { collection } });
            }
            if (name === "trackBatch") {
                requests.push(`batch:${query.ids}`);
                // Seen live: more than 50 at once are refused.
                if (String(query.ids).split(",").length > 50) {
                    return Promise.reject(Object.assign(new Error("Bad Request"), { status: 400 }));
                }
                const body = String(query.ids)
                    .split(",")
                    .map(id => BY_ID.get(id))
                    .filter(song => song && !song.missingFromBatch)
                    .map(song => trackData(Object.keys(CATALOG).find(key => CATALOG[key].id === song.id)));
                return Promise.resolve({ body });
            }
            if (name === "relatedSounds") {
                requests.push(`related:${pathParams.track_id}`);
                const collection = (RELATED[pathParams.track_id] ?? []).map(trackData);
                return Promise.resolve({ body: { collection } });
            }
            return Promise.reject(Object.assign(new Error("not found"), { status: 404 }));
        },
    };

    // The webpack chunk array: pushing a chunk runs its module factories with
    // a `require` whose `.c` is the module cache the adapter scans.
    const require = () => {};
    require.c = {
        m1: { exports: pm },
        m2: { exports: Sound },
        m3: { exports: api },
        m4: { exports: ads },
        m5: { exports: REPEAT },
    };
    const webpackJsonp = [];
    webpackJsonp.push = ([, modules]) => {
        for (const key of Object.keys(modules)) modules[key]({}, {}, require);
    };

    return {
        pm,
        queue,
        api,
        ads,
        requests,
        calls,
        makeItem,
        makeSound,
        webpackJsonp,
        /** The user plays a brand-new list. */
        userPlays(...keys) {
            // Verified live: without a current song the page can't start one.
            if (!pm.getCurrentQueueItem()) throw new TypeError("Cannot read properties of undefined (reading 'sound')");
            pm.replaceQueue(keys.map(makeItem), 0, {});
        },
        /** The user plays a playlist: past its first song, only IDs (verified live). */
        userPlaysPlaylist(...keys) {
            const items = keys.map(makeItem);
            for (const item of items.slice(1)) item.sound._data = { id: item.sound.id, kind: "track" };
            pm.replaceQueue(items, 0, {});
        },
        /**
         * The same with songs in "Next up" (verified live): those stay, right
         * behind the first song, and the rest only comes when asked for.
         */
        userPlaysListOverNextUp(...keys) {
            const nextUp = queue.items.slice(pm.currentIndex + 1).filter(item => item.explicit);
            const [first, ...rest] = keys.map(makeItem);
            pm.hasMoreAhead = () => rest.length > 0;
            pm.pullNext = count => setTimeout(() => {
                for (const item of rest.splice(0, count)) queue.add(item);
            }, 100);
            pm.replaceQueue([first, ...nextUp], 0, {});
        },
        userQueuesNext: key => queue.add({ ...makeItem(key), explicit: true }, { at: pm.currentIndex + 1 }),
        userRemoves: index => queue.remove(queue.at(index)),
        userSeeks: ms => pm.getCurrentSound()?.seek(ms),
        /** The user presses shuffle: what follows the current song is reordered. */
        userShuffles() {
            const start = pm.currentIndex + 1;
            const upcoming = queue.items.slice(start).reverse();
            queue.items.splice(start, upcoming.length, ...upcoming);
            pm._states.shuffle = true;
            queue.trigger("reset");
        },
        userSetsAutoplay: on => pm.toggleState("fallbackEnabled", on),
        userRepeats: (mode = "one") => pm.setRepeatMode(mode),
        /** SoundCloud's own autoplay appends a song after the queue, unmarked as explicit. */
        appendAutoplay(key) {
            queue.items.push(makeAutoplayItem(key));
            queue.trigger("add");
        },
        /** The current song plays to its end. */
        songEnds() {
            const sound = pm.getCurrentSound();
            if (sound) {
                sound._playing = false;
                sound._positionMs = sound.getMediaDuration();
                sound.trigger("finish");
            }
            const next = pm.currentIndex + 1;
            if (queue.items[next]) {
                pm.currentIndex = next;
                activate(queue.items[next], { pause: false });
            } else {
                pm.pauseCurrent();
            }
        },
        startAd() {
            // The song is held paused for as long as the ad runs (verified live).
            const sound = pm.getCurrentSound();
            if (sound) {
                sound._positionMs = sound.currentTime();
                sound._playing = false;
            }
            ads._active = true;
            pm.toggleState("globalPlayLock", true);
        },
        endAd() {
            ads._active = false;
            pm.toggleState("globalPlayLock", false);
            pm.playCurrent();
        },
    };
}

// Verified live: while a Chromium page is hidden and silent, its timers run
// once a second.
const backgroundSetTimeout = (callback, ms, ...args) => setTimeout(callback, Math.max(1_000, ms ?? 0), ...args);

async function loadAdapter(setup, { pageSetTimeout = setTimeout, frame, twice } = {}) {
    const page = createSoundcloud();
    // Start as a page that already played one song and is on its second.
    page.pm.replaceQueue([page.makeItem("a"), page.makeItem("cur")], 1, {});
    const current = page.pm.getCurrentSound();
    current._positionMs = 1_000;
    current._since = Date.now();
    page.calls.length = 0;
    page.requests.length = 0;
    await setup?.(page);

    const events = [];
    let randomId = 0;
    const context = vm.createContext({
        window: { webpackJsonp: page.webpackJsonp },
        performance: { now: () => Date.now() },
        crypto: { randomUUID: () => `generated-${++randomId}` },
        setTimeout: pageSetTimeout,
        clearTimeout,
        setInterval,
        clearInterval,
        console: { info() {}, log() {}, warn() {}, error() {} },
    });
    context.window.top = frame === "sub" ? {} : context.window;
    context.window.__jamEvent = payload => events.push(JSON.parse(payload));

    // The shared matcher goes ahead, as Attune injects it.
    const source = `${await readFile(matcherPath, "utf8")}\n;\n${await readFile(adapterPath, "utf8")}`;
    const script = new vm.Script(source, { filename: fileURLToPath(adapterPath) });
    // A second copy may start while the first is still getting ready.
    if (twice) script.runInContext(context);
    const bridge = await script.runInContext(context);
    if (frame === "sub") return { bridge, page, events, window: context.window };
    // The adapter initialises itself asynchronously; wait until it is ready.
    for (let tries = 0; tries < 200 && !bridge.ready; tries += 1) await sleep(10);
    return { bridge, page, events, window: context.window };
}

const entry = (entryId, key, extra = {}) => ({
    entryId,
    track: { title: CATALOG[key].title, artists: [CATALOG[key].artist.split(", ")[0]], ...extra },
});
const ghost = entryId => ({ entryId, track: { title: "Ghost Song", artists: ["Nobody"] } });

function playback(isPlaying = true, positionMs = 0) {
    return { isPlaying, positionMs, positionCapturedAtMs: Date.now() };
}

const entryIds = state => Array.from(state.queue, item => item.entryId);
const operations = events => events.filter(event => event.type === "Operation").map(event => event.data);
// Local changes are reported after a debounce, seeks at the next poll.
const settle = () => sleep(800);
// Long enough not to be only SoundCloud asking whether there is one.
const adRuns = () => sleep(3_300);

async function loadSession(bridge, keys = ["a", "b", "c"], play = playback()) {
    return bridge.applySnapshot({
        queue: keys.map(key => entry(`session-${key}`, key)),
        currentEntryId: `session-${keys[0]}`,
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

test("SoundCloud adapter exposes the shared bridge API", () => withAdapter(async ({ bridge, events, window }) => {
    assert.equal(bridge.version, 1);
    assert.equal(window.__ATTUNE_BRIDGE_V1__, bridge);
    assert.ok(events.some(event => event.type === "Ready"));

    const state = bridge.getState();
    assert.equal(state.queue.length, 1, "the song that already played is history");
    assert.deepEqual({ ...state.queue[0].track, artists: [...state.queue[0].track.artists] }, {
        title: "Current Song",
        artists: ["Artist One"],
        isrc: "CUR000000001",
        album: "First Album",
        durationMs: 180_000,
        coverUrl: "https://i1.sndcdn.com/artworks-100-t500x500.jpg",
        provider: "SoundCloud",
        providerTrackId: "100",
    });
    assert.equal(state.playback.isPlaying, true);

    const outcome = await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.equal(bridge.getState().playback.isPlaying, false);
}));

test("A comma-separated credit is split into artists, with the uploader", () => withAdapter(async ({ bridge, page }) => {
    await page.userPlays("b");
    const [song] = bridge.getState().queue;
    assert.deepEqual([...song.track.artists], ["Artist B", "Guest"]);
}));

test("Matching is by text, and SoundCloud is not asked for an ISRC", () => withAdapter(async ({ bridge, page }) => {
    await bridge.applySnapshot({
        queue: [{ entryId: "s1", track: { title: "Hotel California - 2013 Remaster", artists: ["Eagles"], isrc: "USEE11300195" } }],
        currentEntryId: "s1",
        playback: playback(),
    });
    assert.equal(bridge.getState().queue[0].track.title, "Hotel California");
    assert.equal(page.pm.getCurrentSound().id, 4);
    assert.ok(!page.requests.some(request => request.startsWith("isrc:")), page.requests.join(" "));
    assert.ok(page.requests.some(request => request.startsWith("search:")));
}));

test("SoundCloud skips upcoming tracks it can't find, play or load, and reports them", () => withAdapter(async ({ bridge, page }) => {
    const outcome = await bridge.applySnapshot({
        queue: [entry("s-a", "a"), ghost("s-ghost"), entry("s-b", "b"), entry("s-snip", "snip"), entry("s-broken", "broken"), entry("s-c", "c")],
        currentEntryId: "s-a",
        playback: playback(),
    });
    assert.deepEqual([...outcome.unavailableEntryIds].sort(), ["s-broken", "s-ghost", "s-snip"]);
    assert.deepEqual(entryIds(bridge.getState()), ["s-a", "s-b", "s-c"]);
    // Array.from rebuilds the list in this realm: the adapter's own array
    // carries the sandbox's Array.prototype, which deepEqual won't match.
    assert.deepEqual(Array.from(page.queue.items, item => item.sound.id), [1, 2, 3]);
}));

test("SoundCloud rejects an unplayable current track and changes nothing", () => withAdapter(async ({ bridge, page }) => {
    await assert.rejects(
        bridge.applySnapshot({ queue: [ghost("s-ghost"), entry("s-a", "a")], currentEntryId: "s-ghost", playback: playback() }),
        error => error.code === "trackUnavailable" && error.details.entryIds.includes("s-ghost"),
    );
    assert.equal(page.pm.getCurrentSound().id, 100, "still on the song that was playing");
}));

test("Joining a paused session ends up paused there, silent, and at the held position", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"], playback(false, 30_000));

    const state = bridge.getState();
    assert.equal(state.currentEntryId, "session-a");
    assert.equal(state.playback.isPlaying, false);
    assert.ok(Math.abs(state.playback.positionMs - 30_000) <= 1_000, `at ${state.playback.positionMs}`);
    assert.equal(page.queue.at(0).sound._everPlayed, false, "a paused join never plays a note");
    await settle();
    assert.deepEqual(operations(events), []);
}));

test("A held position lands quickly on an advance", () => withAdapter(async ({ bridge }) => {
    await loadSession(bridge, ["a", "b"]);
    const startedAt = Date.now();
    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 40_000, isPlaying: true });
    const tookMs = Date.now() - startedAt;
    const state = bridge.getState();
    assert.equal(state.currentEntryId, "session-b");
    assert.ok(Math.abs(state.playback.positionMs - 40_000 - tookMs) <= 1_500, `at ${state.playback.positionMs}`);
    assert.ok(tookMs < 4_000, `took ${tookMs} ms`);
}));

test("Queue edits keep the current track playing", () => withAdapter(async ({ bridge, page }) => {
    await loadSession(bridge, ["a", "b", "c"]);
    page.calls.length = 0;

    await bridge.applyOperation({ type: "queue.insert", index: 1, entry: entry("s-cur", "cur") });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "s-cur", "session-b", "session-c"]);
    await bridge.applyOperation({ type: "queue.remove", entryId: "session-b" });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "s-cur", "session-c"]);
    await bridge.applyOperation({ type: "queue.move", entryId: "session-c", toIndex: 1 });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-c", "s-cur"]);

    assert.ok(!page.calls.some(call => call.startsWith("replaceQueue")), page.calls.join(" "));
    assert.equal(page.pm.getCurrentSound().id, 1);
    assert.equal(bridge.getState().playback.isPlaying, true);
}));

test("The same song twice gets two entries", () => withAdapter(async ({ bridge }) => {
    await bridge.applySnapshot({
        queue: [entry("one", "a"), entry("two", "b"), entry("three", "a")],
        currentEntryId: "one",
        playback: playback(),
    });
    assert.deepEqual(entryIds(bridge.getState()), ["one", "two", "three"]);
}));

test("An empty session queue clears the page's queue", () => withAdapter(async ({ bridge, page }) => {
    await bridge.applySnapshot({ queue: [], currentEntryId: null, playback: playback(false) });
    assert.equal(page.pm.getCurrentSound().isPlaying(), false);
    assert.equal(bridge.getState().queue.length, 0);
    assert.equal(bridge.getState().playback.isPlaying, false);
}));

test("A pause or play pressed in SoundCloud around someone else's change is shared", () => withAdapter(async ({ bridge, page, events }) => {
    // Seen live (2026-12-30) in Spotify, Deezer, SoundCloud and YouTube
    // Music: a pause just before someone's seek was lost.
    const seek = { type: "playback.seek", entryId: "session-a", positionMs: 60_000 };
    const press = playing => (playing ? page.pm.playCurrent() : page.pm.pauseCurrent());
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

test("SoundCloud publishes local changes but not the effects of a remote apply", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"]);
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 20_000 });
    await settle();
    assert.deepEqual(operations(events), [], "remote changes aren't echoed");

    page.pm.pauseCurrent();
    await settle();
    assert.deepEqual(operations(events).map(op => op.type), ["playback.setPlaying"]);
    events.length = 0;

    // Two separate user actions: pressing play, then dragging the seek bar.
    page.pm.playCurrent();
    await settle();
    page.userSeeks(90_000);
    await settle();
    const ops = operations(events);
    assert.deepEqual(ops.map(op => op.type), ["playback.setPlaying", "playback.seek"]);
    assert.ok(Math.abs(ops[1].positionMs - 90_000) <= 1_500);
}));

test("The user's queue edits are published as small operations", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b", "c"]);
    await settle();
    events.length = 0;

    page.userQueuesNext("cur");
    await settle();
    const [insert] = operations(events);
    assert.equal(insert.type, "queue.insert");
    assert.equal(insert.index, 1);
    assert.equal(insert.entry.track.title, "Current Song");
    events.length = 0;

    page.userRemoves(page.pm.currentIndex + 2);
    await settle();
    assert.deepEqual(operations(events), [{ type: "queue.remove", entryId: "session-b" }]);
}));

test("A shuffle during a session is shared as queue changes", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b", "c"]);
    await settle();
    events.length = 0;

    page.userShuffles();
    await settle();
    await settle();
    const ops = operations(events);
    assert.ok(ops.length > 0 && ops.every(op => op.type.startsWith("queue.")), JSON.stringify(ops));
    const titles = Array.from(bridge.getState().queue.slice(1), item => item.track.title);
    assert.deepEqual(titles, ["Song C", "Song B"], "the shuffled order is reflected");
}));

test("A repeat press during a session is reported, and SoundCloud's own repeat goes off again", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;

    page.userRepeats("all");
    await settle();
    assert.deepEqual(operations(events), [{ type: "playback.setRepeat", mode: "one" }]);
    assert.equal(page.pm.repeatMode, "none");
}));

test("With a session's settings a song end is an advance, and they are put back", () => withAdapter(async ({ bridge, page, events }) => {
    page.pm.setRepeatMode("all"); // the user had repeat-all on before the session
    const previous = await bridge.prepareForSession();
    assert.deepEqual({ ...previous }, { autoplay: true, repeatMode: "all", shuffle: false });
    assert.equal(page.pm.repeatMode, "none", "a session turns repeat off");

    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;
    page.songEnds();
    await settle();
    const [advance] = operations(events);
    assert.equal(advance.type, "playback.advance");
    assert.equal(advance.targetEntryId, "session-b");
    events.length = 0;

    // The end of the queue is only a pause.
    page.songEnds();
    await settle();
    assert.deepEqual(operations(events).map(op => op.type), ["playback.setPlaying"]);

    await bridge.restoreAfterSession(previous);
    assert.equal(page.pm.repeatMode, "all", "the user's repeat is put back");
}));

test("The user starting another list replaces the session queue", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;
    page.userPlays("c", "hotel");
    await settle();
    const [replace] = operations(events);
    assert.equal(replace.type, "queue.replace");
    assert.deepEqual(replace.entries.map(item => item.track.title), ["Song C", "Hotel California"]);
}));

test("A new queue starts its current song before the rest is looked up", () => withAdapter(async ({ bridge, page }) => {
    const order = [];
    const callEndpoint = page.api.callEndpoint.bind(page.api);
    page.api.callEndpoint = async (name, pathParams, query) => {
        if (name === "searchCategory") {
            order.push(`lookup:${query.q}`);
            if (String(query.q).toLowerCase().includes("song c")) {
                await sleep(300);
                order.push("found:Song C");
            }
        }
        return callEndpoint(name, pathParams, query);
    };
    const replaceQueue = page.pm.replaceQueue;
    page.pm.replaceQueue = (items, cursor, options) => {
        order.push(`start:${items.map(item => item.sound.id).join(",")}`);
        return replaceQueue(items, cursor, options);
    };
    await loadSession(bridge, ["a", "b", "c"]);
    const started = order.indexOf("start:1");
    assert.ok(started >= 0 && started < order.indexOf("found:Song C"), order.join(" "));
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b", "session-c"]);
}));

test("Holds and waits follow the page, also while its timers run once a second", () => withAdapter(undefined, async ({ bridge }) => {
    const startedAt = Date.now();
    await loadSession(bridge, ["a", "b"], playback(false, 20_000));
    const state = bridge.getState();
    assert.equal(state.playback.isPlaying, false);
    assert.ok(Math.abs(state.playback.positionMs - 20_000) <= 1_000, `at ${state.playback.positionMs}`);
    assert.ok(Date.now() - startedAt < 8_000, `took ${Date.now() - startedAt} ms`);
}, { pageSetTimeout: backgroundSetTimeout }));

test("An advertisement is reported as an interruption while it plays", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;

    assert.equal(bridge.interruption(), null);
    page.startAd();
    await adRuns();
    assert.deepEqual({ ...bridge.interruption() }, { active: true, reason: "ad" }, "a session starting now is told too");
    page.endAd();
    await settle();
    assert.equal(bridge.interruption(), null);
    const interruptions = events.filter(event => event.type === "Interruption").map(event => ({ ...event.data }));
    assert.deepEqual(interruptions, [{ active: true, reason: "ad" }, { active: false, reason: "ad" }]);
}));

test("During a session SoundCloud's own autoplay is only followed: its changes are reported", () => withAdapter(async ({ bridge, page, events }) => {
    const changes = () => events.filter(event => event.type === "Autoplay").map(event => ({ ...event.data }));
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b"]);
    await settle();

    page.userSetsAutoplay(false);
    await settle();
    page.userSetsAutoplay(true);
    await settle();
    assert.deepEqual(changes(), [{ enabled: false }, { enabled: true }]);
    assert.equal(page.pm.getState("fallbackEnabled"), true, "the user's choice stays");
}));

test("SoundCloud's own autoplay song after the session's last is paused and not shared", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await loadSession(bridge, ["a"]);
    await settle();
    page.appendAutoplay("c");
    await settle();
    assert.deepEqual(entryIds(bridge.getState()), ["session-a"], "autoplay songs aren't the session's");
    events.length = 0;

    page.songEnds();
    await settle();
    assert.equal(events.filter(event => event.type === "OwnAutoplay").length, 1);
    assert.deepEqual(operations(events), [], "nothing reaches the session");
    assert.equal(page.pm.getCurrentSound().isPlaying(), false, "paused");
}));

test("SoundCloud recommends a song's related tracks, without the song itself or touching the queue", () => withAdapter(async ({ bridge, page, events }) => {
    const before = page.queue.items.map(item => item.sound.id);
    page.requests.length = 0;
    const tracks = await bridge.recommend(entry("seed", "a"));
    assert.deepEqual(Array.from(tracks, track => [track.title, track.isrc, track.durationMs, track.providerTrackId]), [
        ["Song B", "BBB000000001", 245_000, "2"],
        ["Song C", "CCC000000001", 180_000, "3"],
    ]);
    assert.ok(page.requests.some(request => request === "related:1"), page.requests.join(" "));
    assert.deepEqual(page.queue.items.map(item => item.sound.id), before, "the queue is untouched");
    await settle();
    assert.deepEqual(operations(events), []);
}));

test("SoundCloud has no recommendations when the seed can't be found", () => withAdapter(async ({ bridge }) => {
    assert.deepEqual(Array.from(await bridge.recommend(ghost("seed"))), []);
}));

test("Switching autoplay in Attune switches SoundCloud's own", () => withAdapter(async ({ bridge, page }) => {
    await bridge.prepareForSession();
    await bridge.setAutoplay(false);
    assert.equal(page.pm.getState("fallbackEnabled"), false);
    await bridge.setAutoplay(true);
    assert.equal(page.pm.getState("fallbackEnabled"), true);
}));

test("In an advertisement's or embed's frame the adapter stays out", async () => {
    const { bridge, events, window } = await loadAdapter(undefined, { frame: "sub" });
    assert.equal(bridge, null);
    assert.equal(window.bridge, undefined);
    assert.deepEqual(events, []);
});

test("A song the user starts from the page is theirs, not SoundCloud's autoplay", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await settle();
    events.length = 0;

    page.userPlays("c");
    await settle();
    assert.deepEqual(operations(events).filter(op => op.type === "queue.replace").map(op => op.entries.map(item => item.track.title)), [["Song C"]]);
    assert.ok(!events.some(event => event.type === "OwnAutoplay"));
    assert.equal(page.pm.getCurrentSound().isPlaying(), true, "it plays on");
}));

test("A session started while SoundCloud's autoplay plays shares that song", () => withAdapter(page => {
    page.appendAutoplay("c");
    page.songEnds();
}, async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await settle();
    assert.deepEqual(Array.from(bridge.getState().queue, item => item.track.title), ["Song C"]);
    assert.equal(page.pm.getCurrentSound().isPlaying(), true);

    // The next one it picks is its own idea again.
    page.appendAutoplay("b");
    page.songEnds();
    await settle();
    assert.equal(events.filter(event => event.type === "OwnAutoplay").length, 1);
}));

test("A song started into an advertisement is shared, as playing", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;

    page.userPlays("c", "hotel");
    page.startAd();
    assert.equal(bridge.getState().playback.isPlaying, true, "the advertisement holds the song; nobody paused it");
    await adRuns();
    page.endAd();
    await settle();
    const ops = operations(events);
    assert.deepEqual(ops.map(op => op.type), ["queue.replace"]);
    assert.deepEqual(ops[0].entries.map(item => item.track.title), ["Song C", "Hotel California"]);
}));

test("Pressing play into an advertisement is shared, before it is reported", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"], playback(false, 5_000));
    await settle();
    events.length = 0;

    page.startAd();
    await adRuns();
    page.endAd();
    await settle();
    const order = events.filter(event => event.type !== "PlaystateChange").map(event => event.data.type ?? event.type);
    assert.deepEqual(order.slice(0, 2), ["playback.setPlaying", "Interruption"]);
    assert.equal(operations(events)[0].isPlaying, true);
}));

test("Queue changes during an advertisement are shared before it is reported over", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"]);
    await settle();
    page.startAd();
    await adRuns();
    events.length = 0;

    page.userQueuesNext("cur");
    page.endAd();
    await settle();
    const order = events.filter(event => event.type !== "PlaystateChange").map(event => event.data.type ?? event.type);
    assert.deepEqual(order, ["queue.insert", "Interruption"]);
}));

test("A song end that runs into an advertisement is still an advance", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b", "c"]);
    await settle();
    events.length = 0;

    page.songEnds();
    page.startAd();
    await adRuns();
    const ops = operations(events);
    assert.deepEqual(ops.map(op => [op.type, op.targetEntryId, op.isPlaying]), [["playback.advance", "session-b", true]]);
}));

test("An advertisement during a remote change neither echoes it nor holds it up", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;
    const playCurrent = page.pm.playCurrent;
    page.pm.playCurrent = () => page.startAd();
    const startedAt = Date.now();
    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true });
    assert.ok(Date.now() - startedAt < 4_500, `took ${Date.now() - startedAt} ms`);
    await settle();
    page.pm.playCurrent = playCurrent;
    assert.deepEqual(operations(events), []);
    assert.deepEqual(events.filter(event => event.type === "Interruption").map(event => event.data.active), [true]);
}));

test("A playlist's songs are shared once their details are known", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a"]);
    await settle();
    events.length = 0;
    page.requests.length = 0;

    page.userPlaysPlaylist("c", "b", "broken", "hotel");
    await settle();
    const ops = operations(events);
    assert.deepEqual(ops.map(op => op.type), ["queue.replace"]);
    // "broken" isn't there any more: the others are shared without it.
    assert.deepEqual(ops[0].entries.map(item => item.track.title), ["Song C", "Song B", "Hotel California"]);
    assert.equal(page.requests.filter(request => request.startsWith("batch:")).length, 1, "asked for together, once");
}));

test("A playlist started into an advertisement is shared, also if its details come after it", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a"]);
    await settle();
    events.length = 0;
    const callEndpoint = page.api.callEndpoint.bind(page.api);
    page.api.callEndpoint = async (name, ...rest) => {
        if (name === "trackBatch") await sleep(4_000);
        return callEndpoint(name, ...rest);
    };
    page.userPlaysPlaylist("c", "b");
    page.startAd();
    await adRuns();
    page.endAd();
    await sleep(2_000);
    const order = events.filter(event => event.type !== "PlaystateChange").map(event => event.data.type ?? event.data.active);
    assert.deepEqual(order, [true, "queue.replace", false]);
}));

test("A long queue is loaded in batches SoundCloud accepts", () => withAdapter(async ({ bridge, page }) => {
    const songs = Array.from({ length: 120 }, (_, index) => {
        const song = { ...CATALOG.a, id: 1_000 + index, title: `Long ${index}` };
        CATALOG[`long${index}`] = song;
        BY_ID.set(String(song.id), song);
        return { entryId: `l${index}`, track: { title: song.title, artists: ["Artist A"], provider: "SoundCloud", providerTrackId: String(song.id) } };
    });
    const outcome = await bridge.applySnapshot({ queue: songs, currentEntryId: "l0", playback: playback(false) });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.equal(bridge.getState().queue.length, 120);
    assert.ok(page.requests.filter(request => request.startsWith("batch:")).every(request => request.split(",").length <= 50));
}));

test("Odd text in an upload can't get the queue refused", () => withAdapter(async ({ bridge, page }) => {
    page.userPlays("c");
    Object.assign(page.pm.getCurrentSound()._data, {
        title: "Line\none\t",
        publisher_metadata: { artist: "", isrc: "not an ISRC, sorry", album_title: "\u0000" },
    });
    const [{ track }] = bridge.getState().queue;
    assert.equal(track.title, "Line one");
    assert.equal(track.isrc, null);
    assert.equal(track.album, null);
}));

test("A song slow to start is lined up once it plays", () => withAdapter(async ({ bridge, page, events }) => {
    const playCurrent = page.pm.playCurrent;
    page.pm.playCurrent = () => {
        playCurrent();
        page.pm.getCurrentSound()._since += 900; // loads for as long
    };
    const calledAt = Date.now();
    await loadSession(bridge, ["a", "b"], playback(true, 40_000));
    const off = bridge.getState().playback.positionMs - 40_000 - (Date.now() - calledAt);
    assert.ok(Math.abs(off) <= 300, `off by ${off} ms`);
    await settle();
    assert.deepEqual(operations(events), []);
}));

test("After the last song is removed, the page is silent and can still play", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a"]);
    const outcome = await bridge.applyOperation({ type: "queue.remove", entryId: "session-a" });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.equal(bridge.getState().queue.length, 0);
    assert.equal(page.pm.getCurrentSound().isPlaying(), false);
    await settle();
    assert.deepEqual(operations(events), []);

    // Playing the song that is still there shares it, and so does another.
    page.pm.playCurrent();
    await settle();
    page.userPlays("c");
    await settle();
    assert.deepEqual(
        operations(events).filter(op => op.type === "queue.replace").map(op => op.entries.map(item => item.track.title)),
        [["Song A"], ["Song C"]],
    );
}));

test("An ended session's song is put back just before its end", () => withAdapter(async ({ bridge, page }) => {
    let finished = 0;
    page.pm.on("change:currentSound", () => page.pm.getCurrentSound()?.on("finish", () => { finished += 1; }));
    await loadSession(bridge, ["a"], playback(false, 180_000));
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 180_000 });
    assert.equal(finished, 0, "SoundCloud would move on to its autoplay");
    assert.equal(bridge.getState().playback.positionMs, 179_000);
}));

test("A playlist song added while the session moves on is shared too", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    page.userPlays("a", "b");
    await settle();
    const target = bridge.getState().queue[1].entryId;
    events.length = 0;

    const { setCurrentItem } = page.pm;
    page.pm.setCurrentItem = (item, options) => {
        setCurrentItem(item, options);
        page.queue.add(page.makeItem("c"), {});
    };
    await bridge.applyOperation({ type: "playback.advance", targetEntryId: target, positionMs: 0, isPlaying: true });
    await settle();
    const ops = operations(events);
    assert.deepEqual(ops.map(op => [op.type, op.index, op.entry?.track.title]), [["queue.insert", 1, "Song C"]]);
}));

test("SoundCloud only asking for an advertisement interrupts nothing, and leaves no lag", () => withAdapter(async ({ bridge, page, events }) => {
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;
    const { playCurrent } = page.pm;
    let asked = 0;
    page.pm.playCurrent = () => {
        asked += 1;
        page.pm.playCurrent = () => { asked += 1; playCurrent(); };
        page.startAd();
        setTimeout(() => {
            page.pm.playCurrent = playCurrent;
            page.endAd();
        }, 1_000);
    };
    const calledAt = Date.now();
    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true });
    const off = bridge.getState().playback.positionMs - (Date.now() - calledAt);
    assert.ok(Math.abs(off) <= 300, `off by ${off} ms`);
    assert.equal(asked, 1, "it isn't pressed past");
    await settle();
    assert.deepEqual(events.filter(event => event.type !== "PlaystateChange"), []);
}));

test("A correcting seek that stalls itself is corrected again", () => withAdapter(async ({ bridge, page }) => {
    const { playCurrent } = page.pm;
    page.pm.playCurrent = () => {
        playCurrent();
        const sound = page.pm.getCurrentSound();
        sound._since += 600;
        const { seek } = Object.getPrototypeOf(sound);
        let stalls = 1;
        sound.seek = ms => {
            seek.call(sound, ms);
            if (sound._playing && stalls-- > 0) sound._since += 1_000;
        };
    };
    const calledAt = Date.now();
    await loadSession(bridge, ["a", "b"], playback(true, 40_000));
    const off = bridge.getState().playback.positionMs - 40_000 - (Date.now() - calledAt);
    assert.ok(Math.abs(off) <= 300, `off by ${off} ms`);
}));

test("Seeks that always cost a second are allowed for", () => withAdapter(async ({ bridge, page }) => {
    const { playCurrent } = page.pm;
    page.pm.playCurrent = () => {
        playCurrent();
        const sound = page.pm.getCurrentSound();
        sound._since += 600;
        const { seek } = Object.getPrototypeOf(sound);
        sound.seek = ms => {
            seek.call(sound, ms);
            if (sound._playing) sound._since += 1_000;
        };
    };
    const off = async (id, start) => {
        const calledAt = Date.now();
        await start();
        assert.equal(bridge.getState().currentEntryId, id);
        return bridge.getState().playback.positionMs - (Date.now() - calledAt);
    };
    const first = await off("session-a", () => loadSession(bridge, ["a", "b"], playback(true, 0)));
    assert.ok(Math.abs(first) <= 300, `off by ${first} ms`);
    const startedAt = Date.now();
    const next = await off("session-b", () => bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true }));
    assert.ok(Math.abs(next) <= 300, `off by ${next} ms`);
    assert.ok(Date.now() - startedAt < 4_000, `took ${Date.now() - startedAt} ms`);
    const sought = await off("session-b", () => bridge.applyOperation({ type: "playback.seek", entryId: "session-b", positionMs: 60_000 }));
    assert.ok(Math.abs(sought - 60_000) <= 300, `off by ${sought - 60_000} ms`);
}));

test("A copy replaced while it was starting stays silent", () => withAdapter(undefined, async ({ page, events }) => {
    await sleep(300);
    assert.equal(events.filter(event => event.type === "Ready").length, 1);
    events.length = 0;
    page.userPlays("b");
    await settle();
    assert.equal(operations(events).filter(operation => operation.type === "queue.replace").length, 1);
}, { twice: true }));

test("A playlist the user starts replaces the session's queue", () => withAdapter(async ({ bridge, page, events }) => {
    // Verified live (2026-12-31): everyone heard the playlist's first song,
    // then the old queue, which SoundCloud has as "Next up".
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;

    page.userPlaysListOverNextUp("c", "hotel", "a");
    await sleep(1_500);
    const ops = operations(events);
    assert.deepEqual(ops.map(op => op.type), ["queue.replace"], JSON.stringify(ops));
    assert.deepEqual(Array.from(ops[0].entries, item => item.track.title), ["Song C", "Hotel California", "Song A"]);
    assert.equal(bridge.getState().queue.length, 3);
}));

test("A single song the user plays keeps the session's queue behind it", () => withAdapter(async ({ bridge, page, events }) => {
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;

    page.userPlaysListOverNextUp("c");
    await sleep(1_500);
    const ops = operations(events);
    assert.deepEqual(ops.map(op => op.type), ["queue.replace"]);
    assert.deepEqual(Array.from(ops[0].entries, item => item.track.title), ["Song C", "Song B"]);
}));

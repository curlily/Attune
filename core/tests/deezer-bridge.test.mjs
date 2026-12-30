import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import test from "node:test";

const adapterPath = new URL("../src/adapters/deezer.js", import.meta.url);
const beforeReloadPath = new URL("../src/adapters/deezer_before_reload.js", import.meta.url);
const matcherPath = new URL("../src/adapters/matcher.js", import.meta.url);

// Songs the mock Deezer knows, by a short key. `readable: false` can't be
// played by this account; `missing` is found by search but never returned
// with its details; `fallback` is played in its place.
const CATALOG = {
    cur: { id: 100, title: "Current Song", artist: "Artist One", album: "First Album", seconds: 180, isrc: "CUR000000001" },
    a: { id: 1, title: "Song A", artist: "Artist A", album: "Album A", seconds: 180, isrc: "AAA000000001" },
    b: { id: 2, title: "Song B", artist: "Artist B", guests: ["Guest"], album: "Album B", seconds: 245, isrc: "BBB000000001" },
    c: { id: 3, title: "Song C", artist: "Artist C", album: "Album C", seconds: 180, isrc: "CCC000000001" },
    hotel: { id: 4, title: "Hotel California", version: "(2013 Remaster)", artist: "Eagles", album: "Hotel California", seconds: 391, isrc: "USEE11300195" },
    blocked: { id: 5, title: "Blocked Song", artist: "Artist S", album: "Elsewhere", seconds: 200, isrc: "BLK000000001", readable: false },
    missing: { id: 7, title: "Missing Song", artist: "Artist X", album: "X", seconds: 100, isrc: "XXX000000001", missing: true },
    moved: { id: 8, title: "Moved Song", artist: "Artist M", album: "Old", seconds: 150, isrc: "MOV000000001", readable: false, fallback: "movedNew" },
    movedNew: { id: 9, title: "Moved Song", artist: "Artist M", album: "New", seconds: 150, isrc: "MOV000000002" },
};
const keyOf = id => Object.keys(CATALOG).find(key => String(CATALOG[key].id) === String(id));
const COVER = "5718f7c81c27e0b2417e2a4c45224f8a";

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

/** A song as Deezer's own API returns it. */
function songData(key) {
    const song = CATALOG[key];
    return {
        SNG_ID: String(song.id),
        SNG_TITLE: song.title,
        VERSION: song.version ?? "",
        ART_ID: String(song.id * 10),
        ART_NAME: song.artist,
        ARTISTS: [song.artist, ...(song.guests ?? [])].map(name => ({ ART_NAME: name })),
        ALB_TITLE: song.album,
        ALB_PICTURE: COVER,
        DURATION: String(song.seconds),
        ISRC: song.isrc,
        AVAILABLE: song.readable !== false,
        ...(song.fallback ? { FALLBACK: songData(song.fallback) } : {}),
    };
}

/**
 * A model of Deezer's web player, written from its code: a list of
 * `{ data, context }` with an index that keeps played songs before it, an
 * audio element that is loaded separately from the queue, and an event bus.
 */
function createDeezer() {
    const requests = [];
    const calls = [];
    const page = { requests, calls, loadMs: 20, publicApi: true, seekCostMs: 0 };

    // The event bus: names are objects' values under `player`.
    const player = Object.fromEntries([
        "play", "resume", "playing", "paused", "position", "seek", "seekCompleted", "track_end", "finish", "loading",
        "duration", "tracklist_changed", "displayCurrentSong", "updateCurrentTrack", "repeat_changed", "shuffle_changed",
        "changePlayerType", "trackSkipped", "finishTrackList",
    ].map(name => [name, `EVENT.PLAYER.${name}`]));
    const listeners = new Map();
    const bus = {
        player,
        subscribe(event, callback) {
            if (!listeners.has(event)) listeners.set(event, new Set());
            listeners.get(event).add(callback);
        },
        unsubscribe: (event, callback) => listeners.get(event)?.delete(callback),
        trigger(event, ...args) {
            for (const callback of [...(listeners.get(event) ?? [])]) callback({ type: event }, ...args);
        },
    };
    const fire = (name, ...args) => bus.trigger(player[name], ...args);
    // Queue events come in the next task.
    const queueChanged = type => setTimeout(() => fire("tracklist_changed", { type }), 0);

    let list = [];
    let index = -1;
    let queueIndex = 0;
    let type = "mod";
    let loadToken = 0;
    let loadingNow = false;
    const audio = { id: null, seconds: 0, since: 0, running: false, heard: false };
    const audioPosition = () => audio.seconds + (audio.running ? Math.max(0, Date.now() - audio.since) / 1_000 : 0);

    function setProp(name, value) {
        if (dz[name] === value) return;
        dz[name] = value;
        fire(name, value);
    }

    function runAudio(running, delay = 0) {
        audio.seconds = audioPosition();
        audio.running = running;
        audio.since = Date.now() + delay;
        if (running) audio.heard = true;
    }

    function reportPosition() {
        dz.position = audioPosition();
        fire("position", dz.position, dz.getDuration());
    }

    const ticker = setInterval(() => {
        if (audio.running && Date.now() > audio.since) reportPosition();
    }, 250);

    const makeItem = (data, context) => {
        const playing = data.AVAILABLE === false && data.FALLBACK
            ? { ...data, ...data.FALLBACK, SNG_ID_ORIGIN: data.SNG_ID, FALLBACK: undefined }
            : data;
        const own = `queue_index=${queueIndex++}`;
        return { data: playing, context: { ...context, CONTEXT_ID: [context.CONTEXT_ID, own].filter(Boolean).join(",") } };
    };
    const takes = data => data.AVAILABLE !== false || Boolean(data.FALLBACK);

    const dz = {
        playerLoaded: true,
        playing: false,
        paused: false,
        position: 0,
        repeat: 0,
        shuffle: false,
        muted: false,
        eventAudio: false,
        limited: false,

        getTrackList: whole => (whole ? list : list.map(item => item.data)),
        getTrackListIndex: () => index,
        getNbSongs: () => list.length,
        setNbSongsTotal() {},
        getPosition: () => dz.position,
        // The audio element's own, which can differ from the listed one.
        getDuration: () => page.audioSeconds ?? Number(list[index]?.data.DURATION ?? 0),
        getPlayerType: () => type,
        setPlayerType(value) {
            type = value;
        },
        isPlaying: () => dz.playing,
        isPaused: () => dz.paused,
        isMuted: () => dz.muted,
        isLimited: () => dz.limited,
        // A mix has neither repeat nor shuffle, whatever is set.
        getRepeat: () => (type === "radio" ? 0 : dz.repeat),
        hasValidLicense: async () => true,
        setIndexSong(at) {
            index = at;
        },

        async _play(autoplay = true, loadPaused = false, { offset = 0 } = {}) {
            await null;
            if (!list.length) return false;
            if (dz.adWanted && autoplay) {
                dz.eventAudio = true;
                return false;
            }
            if (!autoplay && !loadPaused) {
                runAudio(false);
                dz.paused = false;
                dz.playing = false;
                return true;
            }
            const { data } = list[index];
            if (audio.id === data.SNG_ID) {
                // Already in the audio element: the offset is ignored, and
                // there is no "loading".
                if (autoplay) dz._resume();
                return true;
            }
            fire("loading", true);
            calls.push(`load:${data.SNG_ID}:${autoplay ? "play" : "paused"}`);
            const token = ++loadToken;
            loadingNow = true;
            runAudio(false);
            Object.assign(audio, { id: data.SNG_ID, seconds: Math.min(offset, dz.getDuration() - 1), heard: false });
            dz.position = audio.seconds;
            // It goes on "playing" while the next song loads, too.
            if (autoplay) fire("play");
            setTimeout(() => {
                if (token !== loadToken) return;
                loadingNow = false;
                fire("duration", dz.getDuration());
                if (autoplay) dz._resume();
                else if (!dz.playing) setProp("paused", true);
            }, page.loadMs);
            return true;
        },
        _resume() {
            // Played to its end, the element starts over.
            if (audio.seconds >= dz.getDuration()) audio.seconds = 0;
            runAudio(true);
            dz.paused = false;
            setProp("playing", true);
        },

        playTrackAtIndex(at, autoplay = true, options = {}) {
            if (type === "ads") return Promise.resolve(false);
            index = at;
            return dz._play(autoplay, false, options);
        },

        async play(options) {
            await null;
            // Deezer copies the options deeply.
            const { data, context, index: at = 0, autoplay = true } = structuredClone(options);
            if (type === "ads") return false;
            calls.push(`play:${data.map(song => song.SNG_ID).join(",")}`);
            const songs = data.filter(takes);
            if (!songs.length) return false;
            type = "mod";
            list = songs.map(song => makeItem(song, context));
            index = at;
            dz.muted = false;
            queueChanged("set");
            await dz._play(autoplay, false);
            return true;
        },

        setTrackList({ data, context, insertIndex, index: at = 0, autoplay, offset = 0 }, add) {
            if (!add) {
                list = data.filter(takes).map(song => makeItem(song, context));
                index = at;
                dz.muted = false;
                queueChanged("set");
                dz._play(autoplay, false);
                return;
            }
            const added = data.filter(takes).map(song => makeItem(song, context));
            const place = insertIndex ?? list.length;
            list.splice(place, 0, ...added);
            if (place <= index) index += added.length;
            dz.position = offset;
            queueChanged("addToQueue");
        },
        removeTracks(at, count) {
            if (list.length <= 1) return false;
            const current = list[index];
            list.splice(at, count);
            const kept = list.indexOf(current);
            index = kept >= 0 ? kept : Math.min(at, list.length - 1);
            queueChanged("remove");
            if (kept < 0) dz._play(dz.playing, false);
            return true;
        },
        orderTracksByQueueIndex(order) {
            const indexOfItem = item => /queue_index=(\d+)/.exec(item.context.CONTEXT_ID)[1];
            const current = list[index];
            const rank = item => {
                const at = order.indexOf(indexOfItem(item));
                return at < 0 ? order.length : at;
            };
            list.sort((left, right) => rank(left) - rank(right));
            index = list.indexOf(current);
            queueChanged("order");
        },
        setEmptyPlayer() {
            list = [];
            index = 0;
            queueChanged("set");
        },
        trigger(name, args) {
            calls.push(`${name}:${args}`);
            if (name !== "audioPlayer_stop") return;
            runAudio(false);
            if (!args[0]) {
                audio.id = null;
                dz.paused = false;
                setProp("playing", false);
            }
        },

        control: {
            canSeek: () => type !== "radio",
            async play() {
                await null;
                if (type === "ads") return;
                if (!dz.playing && !dz.paused) return dz._play(true, false, { offset: dz.position });
                if (dz.adWanted) {
                    dz.eventAudio = true;
                    return;
                }
                dz._resume();
            },
            pause() {
                if (type === "ads") return;
                // The element reports it a moment later, unless it is loading
                // another song by then; one already paused reports nothing.
                if (!audio.running && !loadingNow) return;
                loadingNow = false;
                const token = ++loadToken;
                runAudio(false);
                setTimeout(() => {
                    if (token !== loadToken) return;
                    dz.playing = false;
                    setProp("paused", true);
                }, 5);
            },
            /** A share of the length less one second, not a time. */
            seek(share) {
                assert.ok(share >= 0 && share <= 1, `seek takes 0..1, got ${share}`);
                if (!audio.id || type === "radio") return;
                const { running } = audio;
                audio.running = false;
                audio.seconds = share * Math.max(0, dz.getDuration() - 1);
                fire("seek", share);
                dz.position = audio.seconds;
                fire("seekCompleted", audio.seconds);
                if (running) runAudio(true, page.seekCostMs);
            },
            mute(on) {
                dz.muted = on;
            },
            setRepeat(mode) {
                if (type === "radio") return false;
                dz.repeat = mode;
                fire("repeat_changed", mode);
                return true;
            },
            setShuffle(on) {
                if (type === "radio") return;
                dz.shuffle = on;
                if (on) list = [...list.slice(0, index + 1), ...list.slice(index + 1).reverse()];
                fire("shuffle_changed", on);
                queueChanged(on ? "shuffle" : "unShuffle");
            },
        },
    };

    const state = { user: { id: 4242, hasUpNext: true } };
    const store = {
        getState: () => state,
        dispatch(action) {
            if (action.type === "user/UPDATED_SETTINGS") state.user.hasUpNext = action.data.updatedSettings.global.has_up_next;
            return action;
        },
    };

    const api = {
        getRequest() {},
        async callAsync({ method, data }) {
            if (method === "search.music") {
                requests.push(`search:${data.query}`);
                const term = data.query.toLowerCase();
                return { data: Object.keys(CATALOG).filter(key => term.includes(CATALOG[key].title.toLowerCase())).map(songData) };
            }
            if (method === "song.getListData") {
                requests.push(`songs:${data.sng_ids}`);
                return { data: data.sng_ids.map(keyOf).filter(key => key && !CATALOG[key].missing).map(songData) };
            }
            if (method === "radio.getUpNext") {
                requests.push(`upnext:${data.sng_id}`);
                return { data: ["a", "b", "blocked", "c"].map(songData) };
            }
            if (method === "user.setSettings") {
                requests.push(`settings:${JSON.stringify(data.settings)}`);
                return true;
            }
            throw Object.assign(new Error(`unknown method ${method}`), { name: "UNKNOWN" });
        },
    };

    // Deezer's public API, asked for an ISRC.
    async function fetch(url) {
        const isrc = /^https:\/\/api\.deezer\.com\/track\/isrc:(\w+)$/.exec(url)?.[1];
        requests.push(`isrc:${isrc}`);
        if (!page.publicApi) throw new TypeError("Failed to fetch");
        const song = Object.values(CATALOG).find(known => known.isrc === isrc);
        return {
            json: async () => (song
                ? { id: song.id, title: song.title, title_short: song.title, title_version: song.version ?? "", isrc, duration: song.seconds,
                    readable: song.readable !== false, artist: { name: song.artist }, album: { title: song.album }, md5_image: COVER }
                : { error: { type: "DataException", message: "no data", code: 800 } }),
        };
    }

    // Webpack: `push` runs a function with a `require` that hides its cache.
    // The adapter reads the player's own module for what it imports.
    const modules = {
        "Bu+s": () => ({ A: bus }),
        nrKQ: () => ({ A: api }),
        xUZv: () => ({ A: store }),
        CxZw: () => ({ A: { READABLE: 0, checkSongAvailable: song => (song.AVAILABLE === false ? 2 : 0) } }),
        dzPl(t, e, n) { const kt = n("Bu+s"), d = n("nrKQ"), I = n("xUZv"), c = n("CxZw"); window.dzPlayer = [kt, d, I, c]; },
        // Never loaded by the page, so the adapter must not run it.
        unused() { throw new Error("ran a module the page hadn't"); },
    };
    const require = id => modules[id]();
    require.m = modules;
    const webpackJsonpDeezer = [];
    webpackJsonpDeezer.push = ([, , run]) => run?.(require);

    function start(keys, at, context) {
        list = keys.map(key => makeItem(songData(key), context));
        index = at;
        audio.id = null;
        queueChanged("set");
    }

    return Object.assign(page, {
        dz,
        bus,
        sessionStorage: {
            values: new Map(),
            getItem: key => page.sessionStorage.values.get(key) ?? null,
            setItem: (key, value) => void page.sessionStorage.values.set(key, String(value)),
            removeItem: key => void page.sessionStorage.values.delete(key),
        },
        /** Deezer after a reload: its default list, nothing loaded. */
        async reload(beforeReload) {
            await vm.runInNewContext(beforeReload, { window: { dzPlayer: dz }, sessionStorage: page.sessionStorage, setTimeout });
            assert.equal(dz.playing, false, "Deezer would ask before leaving a page that plays");
            type = "mod";
            loadToken += 1;
            Object.assign(dz, { repeat: 0, shuffle: false, muted: false, paused: false, position: 0 });
            start(["hotel", "c"], 0, { ID: "1", TYPE: "player_default_playlist", CONTEXT_ID: "" });
            await sleep(10);
        },
        state,
        fetch,
        webpackJsonpDeezer,
        stop: () => clearInterval(ticker),
        audio,
        audioMs: () => Math.round(audioPosition() * 1_000),
        songIds: () => list.map(item => Number(item.data.SNG_ID)),
        currentId: () => Number(list[index]?.data.SNG_ID),
        rawIndex: () => index,
        /** The user plays a new list. */
        async userPlays(...keys) {
            type = "mod";
            start(keys, 0, { ID: "9", TYPE: "album_page", CONTEXT_ID: "" });
            await dz._play(true, false);
        },
        /** The user starts a mix, such as Flow. */
        async userStartsMix(...keys) {
            type = "radio";
            start(keys, 0, { ID: "4242", TYPE: "dynamic_page_user_radio", CONTEXT_ID: "" });
            await dz._play(true, false);
        },
        userQueuesNext: key => dz.setTrackList({ data: [songData(key)], context: { TYPE: "search_page" }, insertIndex: index + 1, offset: dz.position }, true),
        userRemoves: at => dz.removeTracks(at, 1),
        userSeeks: ms => dz.control.seek(ms / 1_000 / (dz.getDuration() - 1)),
        /** The current song plays to its end. */
        async songEnds({ upNext = [], gapless = false } = {}) {
            runAudio(false);
            audio.seconds = dz.getDuration();
            dz.playing = false;
            fire("track_end");
            fire("finish");
            if (gapless) {
                // The next song was loaded ahead and simply follows. The order
                // as recorded live (2026-12-30): the old song is still the
                // current one as it "loads" and the position goes to 0.
                Object.assign(audio, { id: list[index + 1].data.SNG_ID, seconds: 0 });
                runAudio(true);
                dz.playing = true;
                fire("loading", false);
                reportPosition();
                await sleep(15);
                index += 1;
                fire("position", 0);
                fire("play");
                fire("duration", dz.getDuration());
            } else if (index + 1 < list.length) {
                index += 1;
                await dz._play(true, false);
            } else if (upNext.length) {
                type = "radio";
                start(upNext, 0, { ID: "1", TYPE: "up_next_artist", CONTEXT_ID: "" });
                await dz._play(true, false);
            } else {
                // Nothing follows: back to the first song, paused.
                index = 0;
                const rewound = dz._play(false, true);
                fire("finishTrackList");
                await rewound;
            }
        },
        startAd() {
            dz.control.pause();
            index -= 1;
            type = "ads";
            fire("changePlayerType", type);
        },
        async endAd() {
            dz.adWanted = false;
            dz.eventAudio = false;
            type = "mod";
            fire("changePlayerType", type);
            index += 1;
            await dz._play(true, false);
        },
    });
}

// While a Chromium page is hidden and silent, its timers run once a second.
const backgroundSetTimeout = (callback, ms, ...args) => setTimeout(callback, Math.max(1_000, ms ?? 0), ...args);

async function loadAdapter(setup, { pageSetTimeout = setTimeout, frame, protocol = "https:", twice, clockSpeed = 1 } = {}) {
    const page = createDeezer();
    // Start as a page that already played one song and is on its second.
    await page.userPlays("a", "cur");
    await sleep(30);
    await page.songEnds();
    await sleep(30);
    page.calls.length = 0;
    page.requests.length = 0;
    await setup?.(page);

    const events = [];
    let randomId = 0;
    const context = vm.createContext({
        window: { webpackJsonpDeezer: page.webpackJsonpDeezer, dzPlayer: page.dz, location: { protocol }, sessionStorage: page.sessionStorage },
        performance: { now: () => Date.now() * clockSpeed },
        crypto: { randomUUID: () => `generated-${++randomId}` },
        fetch: page.fetch,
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
    return { bridge, page, events, window: context.window };
}

const entry = (entryId, key, extra = {}) => ({
    entryId,
    track: { title: CATALOG[key].title, artists: [CATALOG[key].artist], ...extra },
});
const ghost = entryId => ({ entryId, track: { title: "Ghost Song", artists: ["Nobody"] } });
const playback = (isPlaying = true, positionMs = 0) => ({ isPlaying, positionMs, positionCapturedAtMs: Date.now() });
const entryIds = state => Array.from(state.queue, item => item.entryId);
const operations = events => events.filter(event => event.type === "Operation").map(event => event.data);
const near = (actual, wanted, tolerance = 1_000) =>
    assert.ok(Math.abs(actual - wanted) <= tolerance, `at ${actual}, wanted ${wanted}`);
// Local changes are reported after a debounce, seeks at the next poll.
const settle = () => sleep(800);
// Long enough not to be only Deezer asking whether there is one.
const adRuns = () => sleep(3_300);

const loadSession = (bridge, keys = ["a", "b", "c"], play = playback()) => bridge.applySnapshot({
    queue: keys.map(key => entry(`session-${key}`, key)),
    currentEntryId: `session-${keys[0]}`,
    playback: play,
});

async function withAdapter(run, { setup, ...options } = {}) {
    const loaded = await loadAdapter(setup, options);
    try {
        await run(loaded);
    } finally {
        // Stops the timers so the test process can exit.
        await loaded.bridge?.dispose();
        loaded.page.stop();
    }
}


test("Deezer adapter", { concurrency: 8 }, async suite => {
    const it = (name, run, options) => suite.test(name, () => withAdapter(run, options));
    await Promise.all([
        it("exposes the shared bridge API", async ({ bridge, events, window }) => {
            assert.equal(bridge.version, 1);
            assert.equal(bridge.ready, true);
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
                coverUrl: `https://cdn-images.dzcdn.net/images/cover/${COVER}/500x500-000000-80-0-0.jpg`,
                provider: "Deezer",
                providerTrackId: "100",
            });
            assert.equal(state.playback.isPlaying, true);

            const outcome = await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
            assert.deepEqual([...outcome.unavailableEntryIds], []);
            assert.equal(bridge.getState().playback.isPlaying, false);
        }),

        it("puts the queue back after Attune's reload, playing on", async ({ bridge, page, events }) => {
            assert.deepEqual(page.songIds(), [1, 2, 3, 1]);
            assert.equal(page.currentId(), 2);
            const state = bridge.getState();
            assert.deepEqual(Array.from(state.queue, item => item.track.title), ["Song B", "Song C", "Song A"]);
            assert.equal(state.playback.isPlaying, true);
            near(page.audioMs(), 61_000, 1_500);
            assert.deepEqual([page.dz.repeat, page.dz.shuffle, page.dz.muted], [1, true, true]);
            assert.equal(page.sessionStorage.values.size, 0);
            await settle();
            assert.deepEqual(operations(events), []);
        }, {
            setup: async page => {
                await page.userPlays("a", "b", "c", "a");
                await sleep(30);
                await page.dz.playTrackAtIndex(1, true);
                await sleep(30);
                page.userSeeks(60_000);
                Object.assign(page.dz, { repeat: 1, shuffle: true, muted: true });
                await page.reload(await readFile(beforeReloadPath, "utf8"));
            },
        }),

        it("leaves an old saved queue alone", async ({ page }) => {
            assert.deepEqual(page.songIds(), [4, 3]);
            assert.equal(page.sessionStorage.values.size, 0);
        }, {
            setup: async page => {
                await page.reload(await readFile(beforeReloadPath, "utf8"));
                const { values } = page.sessionStorage;
                for (const [key, value] of values) values.set(key, JSON.stringify({ ...JSON.parse(value), at: Date.now() - 120_000 }));
            },
        }),

        it("shares every credited artist and the version", async ({ bridge, page }) => {
            await page.userPlays("b", "hotel");
            const [b, hotel] = bridge.getState().queue;
            assert.deepEqual([...b.track.artists], ["Artist B", "Guest"]);
            assert.equal(hotel.track.title, "Hotel California (2013 Remaster)");
        }),

        it("finds a song by ISRC without searching", async ({ bridge, page }) => {
            await bridge.applySnapshot({
                queue: [entry("s1", "hotel", { isrc: "USEE11300195" })], currentEntryId: "s1", playback: playback(),
            });
            assert.equal(page.currentId(), 4);
            assert.ok(page.requests.includes("isrc:USEE11300195"));
            assert.ok(!page.requests.some(request => request.startsWith("search:")), page.requests.join(" "));
        }),

        it("falls back to a search when the ISRC lookup fails", async ({ bridge, page }) => {
            page.publicApi = false;
            await bridge.applySnapshot({
                queue: [entry("s1", "a", { isrc: "AAA000000001" })], currentEntryId: "s1", playback: playback(),
            });
            assert.equal(page.currentId(), 1);
            assert.ok(page.requests.some(request => request.startsWith("search:")));
        }),

        it("plays another Deezer listener's exact song without a lookup", async ({ bridge, page }) => {
            await bridge.applySnapshot({
                queue: [entry("s1", "c", { provider: "Deezer", providerTrackId: "3" })], currentEntryId: "s1", playback: playback(),
            });
            assert.equal(page.currentId(), 3);
            assert.deepEqual(page.requests, ["songs:3"]);
        }),

        it("skips upcoming songs it can't find, play or load, and reports them", async ({ bridge, page }) => {
            const outcome = await bridge.applySnapshot({
                queue: [
                    entry("s-a", "a"), ghost("s-ghost"), entry("s-b", "b"), entry("s-blocked", "blocked"),
                    entry("s-missing", "missing", { provider: "Deezer", providerTrackId: "7" }), entry("s-c", "c"),
                ],
                currentEntryId: "s-a",
                playback: playback(),
            });
            assert.deepEqual([...outcome.unavailableEntryIds].sort(), ["s-blocked", "s-ghost", "s-missing"]);
            assert.deepEqual(entryIds(bridge.getState()), ["s-a", "s-b", "s-c"]);
            assert.deepEqual(page.songIds(), [1, 2, 3]);
        }),

        it("follows a song Deezer plays a stand-in for", async ({ bridge, page, events }) => {
            const exact = { provider: "Deezer", providerTrackId: "8" };
            const outcome = await bridge.applySnapshot({
                queue: [entry("s-moved", "moved", exact), entry("s-a", "a"), entry("s-again", "moved", exact)],
                currentEntryId: "s-moved",
                playback: playback(),
            });
            assert.deepEqual([...outcome.unavailableEntryIds], []);
            assert.deepEqual(page.songIds(), [9, 1, 9]);
            assert.deepEqual(entryIds(bridge.getState()), ["s-moved", "s-a", "s-again"]);
            await settle();
            assert.deepEqual(operations(events), []);
        }),

        it("rejects an unplayable current song and changes nothing", async ({ bridge, page }) => {
            for (const bad of [ghost("s-bad"), entry("s-bad", "blocked", { provider: "Deezer", providerTrackId: "5" })]) {
                await assert.rejects(
                    bridge.applySnapshot({ queue: [bad, entry("s-a", "a")], currentEntryId: "s-bad", playback: playback() }),
                    error => error.code === "trackUnavailable" && error.details.entryIds.includes("s-bad"),
                );
                assert.equal(page.currentId(), 100, "still on the song that was playing");
            }
        }),

        it("joins a paused session paused there, without a sound", async ({ bridge, page, events }) => {
            await loadSession(bridge, ["a", "b"], playback(false, 30_000));
            const state = bridge.getState();
            assert.equal(state.currentEntryId, "session-a");
            assert.equal(state.playback.isPlaying, false);
            near(state.playback.positionMs, 30_000);
            near(page.audioMs(), 30_000);
            assert.equal(page.audio.heard, false, "a paused join never plays a note");
            await settle();
            assert.deepEqual(operations(events), []);
        }),

        it("moves on to a paused song from a playing one", async ({ bridge, page }) => {
            await loadSession(bridge, ["a", "b"]);
            await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 20_000, isPlaying: false });
            const state = bridge.getState();
            assert.equal(state.currentEntryId, "session-b");
            assert.equal(state.playback.isPlaying, false);
            assert.equal(page.audio.heard, false);
            near(page.audioMs(), 20_000);
        }),

        it("seeks by the loaded song's real length, not the listed one", async ({ bridge, page }) => {
            page.audioSeconds = 120;
            const startedAt = Date.now();
            await loadSession(bridge, ["a", "b"]);
            await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 60_000 });
            assert.ok(Date.now() - startedAt < 4_000);
            near(page.audioMs(), 60_000, 1_500);
        }),

        it("joins a playing session at its position", async ({ bridge, page }) => {
            const startedAt = Date.now();
            await loadSession(bridge, ["a", "b"], playback(true, 60_000));
            near(page.audioMs(), 60_000 + Date.now() - startedAt, 400);
        }),

        it("lands on a held position on an advance", async ({ bridge, page }) => {
            await loadSession(bridge, ["a", "b"]);
            const startedAt = Date.now();
            await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 40_000, isPlaying: true });
            const tookMs = Date.now() - startedAt;
            assert.equal(bridge.getState().currentEntryId, "session-b");
            near(page.audioMs(), 40_000 + tookMs, 400);
            assert.ok(tookMs < 4_000, `took ${tookMs} ms`);
        }),

        it("seeks by time, also to near the end, playing and paused", async ({ bridge, page }) => {
            await loadSession(bridge, ["b"]);
            const startedAt = Date.now();
            await bridge.applyOperation({ type: "playback.seek", entryId: "session-b", positionMs: 100_000 });
            near(page.audioMs(), 100_000 + Date.now() - startedAt, 400);
            await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
            await bridge.applyOperation({ type: "playback.seek", entryId: "session-b", positionMs: 245_000 });
            near(page.audioMs(), 244_000, 50);
            assert.equal(bridge.getState().playback.isPlaying, false);
        }),

        it("starts the same song again from the asked position", async ({ bridge, page }) => {
            await bridge.applySnapshot({ queue: [entry("one", "a"), entry("two", "a")], currentEntryId: "one", playback: playback(true, 90_000) });
            await bridge.applyOperation({ type: "playback.advance", targetEntryId: "two", positionMs: 0, isPlaying: true });
            assert.equal(bridge.getState().currentEntryId, "two");
            near(page.audioMs(), 500, 1_500);
        }),

        it("keeps the current song playing through queue edits", async ({ bridge, page, events }) => {
            await loadSession(bridge, ["a", "b", "c"]);
            page.calls.length = 0;
            await bridge.applyOperation({ type: "queue.insert", index: 1, entry: entry("s-cur", "cur") });
            assert.deepEqual(entryIds(bridge.getState()), ["session-a", "s-cur", "session-b", "session-c"]);
            await bridge.applyOperation({ type: "queue.remove", entryId: "session-b" });
            assert.deepEqual(entryIds(bridge.getState()), ["session-a", "s-cur", "session-c"]);
            await bridge.applyOperation({ type: "queue.move", entryId: "session-c", toIndex: 1 });
            assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-c", "s-cur"]);
            assert.deepEqual(page.songIds(), [1, 3, 100]);
            assert.deepEqual(page.calls, [], "nothing was started or loaded");
            assert.equal(bridge.getState().playback.isPlaying, true);
            await settle();
            assert.deepEqual(operations(events), []);
        }),

        it("changes the current song by insert, move and remove", async ({ bridge, page }) => {
            await loadSession(bridge, ["a", "b"]);
            await bridge.applyOperation({ type: "queue.insert", index: 0, entry: entry("s-c", "c") });
            assert.deepEqual(entryIds(bridge.getState()), ["s-c", "session-a", "session-b"]);
            assert.equal(page.audio.id, "3");
            await bridge.applyOperation({ type: "queue.move", entryId: "session-b", toIndex: 0 });
            assert.deepEqual(entryIds(bridge.getState()), ["session-b", "s-c", "session-a"]);
            assert.equal(page.audio.id, "2");
            await bridge.applyOperation({ type: "queue.remove", entryId: "session-b" });
            assert.deepEqual(entryIds(bridge.getState()), ["s-c", "session-a"]);
            assert.equal(page.audio.id, "3");
        }),

        it("gives the same song twice two entries", async ({ bridge }) => {
            await bridge.applySnapshot({
                queue: [entry("one", "a"), entry("two", "b"), entry("three", "a")], currentEntryId: "one", playback: playback(),
            });
            assert.deepEqual(entryIds(bridge.getState()), ["one", "two", "three"]);
        }),

        it("goes silent for an empty queue, and can still play after", async ({ bridge, page }) => {
            await bridge.applySnapshot({ queue: [], currentEntryId: null, playback: playback(false) });
            assert.equal(page.audio.running, false);
            assert.equal(bridge.getState().queue.length, 0);
            assert.equal(bridge.getState().playback.isPlaying, false);
            await loadSession(bridge, ["cur"]);
            assert.equal(page.audio.running, true);
        }),

        it("publishes local changes but not a remote one's effects", async ({ bridge, page, events }) => {
            await loadSession(bridge, ["a", "b"]);
            await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 20_000 });
            await settle();
            assert.deepEqual(operations(events), [], "remote changes aren't echoed");

            page.dz.control.pause();
            await settle();
            assert.deepEqual(operations(events).map(op => op.type), ["playback.setPlaying"]);
            events.length = 0;

            await page.dz.control.play();
            await settle();
            page.userSeeks(90_000);
            await settle();
            const ops = operations(events);
            assert.deepEqual(ops.map(op => op.type), ["playback.setPlaying", "playback.seek"]);
            near(ops[1].positionMs, 90_000, 1_500);
        }),

        it("follows a change just after a gapless one without waiting", async ({ bridge, page }) => {
            // Seen live: up to 30 s, and every change after it waited too.
            await loadSession(bridge, ["a", "b", "c"]);
            await settle();
            await page.songEnds({ gapless: true });
            const startedAt = Date.now();
            await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 10_000, isPlaying: true });
            assert.ok(Date.now() - startedAt < 4_000, `took ${Date.now() - startedAt} ms`);
            near(page.audioMs(), 10_000 + Date.now() - startedAt, 700);
        }),

        it("follows a gapless change of song, and seeks in the new one at once", async ({ bridge, page, events }) => {
            await loadSession(bridge, ["a", "b", "c"], playback(true, 170_000));
            await settle();
            await page.songEnds({ gapless: true });
            near(bridge.getState().playback.positionMs, 0, 300);
            await settle();
            await settle();
            const ops = operations(events);
            assert.deepEqual(ops.map(op => [op.type, op.targetEntryId]), [["playback.advance", "session-b"]]);
            near(ops[0].positionMs, 500, 700);
            const startedAt = Date.now();
            page.calls.length = 0;
            await bridge.applyOperation({ type: "playback.seek", entryId: "session-b", positionMs: 50_000 });
            assert.ok(Date.now() - startedAt < 2_000, `took ${Date.now() - startedAt} ms`);
            assert.deepEqual(page.calls, []);
            near(page.audioMs(), 50_000 + Date.now() - startedAt, 400);
        }),

        it("reports nothing while a song simply plays", async ({ bridge, events }) => {
            await loadSession(bridge, ["a", "b"]);
            events.length = 0;
            await sleep(3_000);
            assert.deepEqual(operations(events), []);
        }),

        it("publishes queue edits as small operations", async ({ bridge, page, events }) => {
            await loadSession(bridge, ["a", "b", "c"]);
            await settle();
            page.userQueuesNext("cur");
            await settle();
            const [insert] = operations(events);
            assert.equal(insert.type, "queue.insert");
            assert.equal(insert.index, 1);
            assert.equal(insert.entry.track.title, "Current Song");
            events.length = 0;
            page.userRemoves(page.rawIndex() + 2);
            await settle();
            assert.deepEqual(operations(events), [{ type: "queue.remove", entryId: "session-b" }]);
        }),

        it("shares a new list as a replaced queue", async ({ bridge, page, events }) => {
            await loadSession(bridge, ["a", "b"]);
            await settle();
            await page.userPlays("c", "cur");
            await settle();
            const ops = operations(events);
            assert.equal(ops[0].type, "queue.replace");
            assert.deepEqual(ops[0].entries.map(item => item.track.title), ["Song C", "Current Song"]);
        }),

        it("shares a shuffle as queue changes", async ({ bridge, page, events }) => {
            await bridge.prepareForSession();
            await loadSession(bridge, ["a", "b", "c"]);
            await settle();
            page.dz.control.setShuffle(true);
            await settle();
            const ops = operations(events);
            assert.ok(ops.length > 0 && ops.every(op => op.type.startsWith("queue.")), JSON.stringify(ops));
            assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-c", "session-b"]);
        }),

        it("reports a repeat press and switches Deezer's own off", async ({ bridge, page, events }) => {
            await bridge.prepareForSession();
            await loadSession(bridge, ["a", "b"]);
            await settle();
            page.dz.control.setRepeat(2);
            await settle();
            assert.deepEqual(operations(events), [{ type: "playback.setRepeat", mode: "one" }]);
            assert.equal(page.dz.repeat, 0);
        }),

        it("turns repeat and shuffle off for a session, and back on after", async ({ bridge, page, events }) => {
            const previous = await bridge.prepareForSession();
            assert.deepEqual({ ...previous }, { autoplay: true, repeatMode: 1, shuffle: true });
            assert.deepEqual([page.dz.repeat, page.dz.shuffle], [0, false]);
            assert.equal(page.state.user.hasUpNext, true, "autoplay is only read");
            await loadSession(bridge, ["a", "b"]);
            await settle();
            await page.songEnds();
            await settle();
            const ops = operations(events);
            assert.deepEqual(ops.map(op => [op.type, op.targetEntryId]), [["playback.advance", "session-b"]]);
            await bridge.restoreAfterSession(previous);
            assert.deepEqual([page.dz.repeat, page.dz.shuffle], [1, true]);
        }, {
            setup: page => {
                page.dz.repeat = 1;
                page.dz.shuffle = true;
            },
        }),

        it("stays on the session's last song when the list ends", async ({ bridge, page, events }) => {
            await bridge.prepareForSession();
            await loadSession(bridge, ["a", "b"]);
            await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true });
            await settle();
            events.length = 0;
            await page.songEnds();
            await settle();
            const { currentEntryId, playback: ended } = bridge.getState();
            assert.deepEqual([currentEntryId, ended.isPlaying, ended.positionMs], ["session-b", false, 245_000]);
            assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: false }]);

            // Played again, it starts over.
            events.length = 0;
            await page.dz.control.play();
            await settle();
            near(bridge.getState().playback.positionMs, 800, 800);
            assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: true }]);
        }),

        it("pauses Deezer's own autoplay and doesn't share it", async ({ bridge, page, events }) => {
            await bridge.prepareForSession();
            await loadSession(bridge, ["a"]);
            await settle();
            events.length = 0;
            await page.songEnds({ upNext: ["c", "b"] });
            await settle();
            assert.equal(events.filter(event => event.type === "OwnAutoplay").length, 1);
            assert.deepEqual(operations(events), []);
            assert.equal(page.audio.running, false);
            // The runtime puts the session's song back.
            await loadSession(bridge, ["a", "b"], playback(false, 0));
            assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b"]);
        }),

        it("shares the autoplay song a session is started on", async ({ bridge }) => {
            await bridge.prepareForSession();
            const titles = bridge.getState().queue.map(item => item.track.title);
            assert.deepEqual([...titles], ["Song C"], "but not what Deezer lined up after it");
        }, { setup: async page => { await page.songEnds({ upNext: ["c", "b"] }); await sleep(30); } }),

        it("reports changes of Deezer's autoplay, and switches it when asked", async ({ bridge, page, events }) => {
            await bridge.prepareForSession();
            page.state.user.hasUpNext = false;
            await settle();
            assert.deepEqual(events.filter(event => event.type === "Autoplay").map(event => event.data), [{ enabled: false }]);
            await bridge.setAutoplay(true);
            assert.equal(page.state.user.hasUpNext, true);
            assert.ok(page.requests.includes('settings:{"global":{"has_up_next":true}}'));
        }),

        it("recommends what Deezer would play next, without touching the queue", async ({ bridge, page, events }) => {
            const tracks = await bridge.recommend(entry("s-a", "a"));
            assert.deepEqual([...tracks].map(track => track.providerTrackId), ["2", "3"]);
            assert.equal(page.currentId(), 100);
            assert.deepEqual([...(await bridge.recommend(ghost("x")))], []);
            assert.deepEqual(operations(events), []);
        }),

        it("follows a seek during a mix, where Deezer refuses them", async ({ bridge, page, events }) => {
            await bridge.prepareForSession();
            await page.userStartsMix("a", "b", "c");
            await settle();
            const ids = bridge.getState().queue.map(({ entryId }) => entryId);
            events.length = 0;

            // Lining up after a pause isn't worth ending the mix for.
            await bridge.applyOperation({ type: "playback.seek", entryId: ids[0], positionMs: page.audioMs() + 400 });
            assert.equal(page.dz.getPlayerType(), "radio");

            await bridge.applyOperation({ type: "playback.seek", entryId: ids[0], positionMs: 60_000 });
            near(page.audioMs(), 60_000, 1_000);
            assert.deepEqual(page.songIds(), [1, 2, 3]);
            assert.deepEqual(bridge.getState().queue.map(({ entryId }) => entryId), ids);
            assert.equal(page.dz.playing, true);

            await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
            await bridge.applyOperation({ type: "playback.seek", entryId: ids[0], positionMs: 20_000 });
            near(page.audioMs(), 20_000, 500);
            assert.equal(page.dz.playing, false);
            await settle();
            assert.deepEqual(operations(events), []);
        }),

        it("shares a pause or play pressed around someone else's change", async ({ bridge, page, events }) => {
            // Seen live (2026-12-30) in Spotify, Deezer, SoundCloud and YouTube
            // Music: a pause just before someone's seek was lost.
            const seek = { type: "playback.seek", entryId: "session-a", positionMs: 60_000 };
            const press = playing => (playing ? page.dz.control.play() : page.dz.control.pause());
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
        }),

        it("reports an advertisement as an interruption", async ({ bridge, page, events }) => {
            await loadSession(bridge, ["a", "b"]);
            await settle();
            events.length = 0;
            page.startAd();
            await adRuns();
            assert.deepEqual(events.filter(event => event.type === "Interruption").map(event => event.data), [{ active: true, reason: "ad" }]);
            assert.equal(bridge.getState().currentEntryId, "session-a");
            await page.endAd();
            await settle();
            assert.deepEqual(events.filter(event => event.type === "Interruption").at(-1).data, { active: false, reason: "ad" });
            assert.deepEqual(operations(events), []);
        }),

        it("isn't interrupted by Deezer only asking for an advertisement", async ({ bridge, page, events }) => {
            await loadSession(bridge, ["a", "b"]);
            await settle();
            events.length = 0;
            page.dz.eventAudio = true;
            await sleep(1_000);
            page.dz.eventAudio = false;
            await settle();
            assert.deepEqual(events.filter(event => event.type === "Interruption"), []);
            assert.deepEqual(operations(events), []);
        }),

        it("lines up a song that is slow to start, and seeks that cost time", async ({ bridge, page }) => {
            page.loadMs = 1_200;
            page.seekCostMs = 700;
            const startedAt = Date.now();
            await loadSession(bridge, ["a"], playback(true, 30_000));
            near(page.audioMs(), 30_000 + Date.now() - startedAt, 500);
        }),

        it("follows the page while its timers run once a second", async ({ bridge }) => {
            await loadSession(bridge, ["a", "b"]);
            const startedAt = Date.now();
            await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
            assert.ok(Date.now() - startedAt < 1_500, `took ${Date.now() - startedAt} ms`);
        }, { pageSetTimeout: backgroundSetTimeout }),

        it("leaves the sound off if the user muted it", async ({ bridge, page }) => {
            page.dz.muted = true;
            await loadSession(bridge, ["a"]);
            assert.equal(page.dz.muted, true);
        }),

        it("refuses an account that only plays 30 seconds", async ({ bridge, page }) => {
            page.dz.limited = true;
            await assert.rejects(loadSession(bridge, ["a"]), /30 seconds/);
            assert.equal(page.currentId(), 100);
        }),

        it("cleans odd text and never shares an upload's ID", async ({ bridge, page }) => {
            const { data } = page.dz.getTrackList(true)[page.rawIndex()];
            Object.assign(data, { SNG_ID: "-55", SNG_TITLE: `Odd\u0007${"x".repeat(300)}`, ISRC: "no good!", ALB_PICTURE: "../x" });
            const [{ track }] = bridge.getState().queue;
            assert.ok(track.title.startsWith("Odd x") && track.title.length <= 120);
            assert.deepEqual([track.isrc, track.coverUrl, track.providerTrackId], [null, null, undefined]);
        }),

        it("asks for sign-in when nobody is", async ({ bridge, events }) => {
            assert.equal(bridge.ready, false);
            assert.match(events.find(event => event.type === "Error").data, /Sign in to Deezer/);
        }, { setup: page => { page.state.user.id = 0; }, clockSpeed: 60 }),

        it("stays out of embedded frames and the login page", async ({ bridge }) => {
            assert.equal(bridge, null);
        }, { frame: "sub" }),
        it("stays out of the app's own login page", async ({ bridge }) => {
            assert.equal(bridge, null);
        }, { protocol: "file:" }),

        it("stays silent as a copy replaced while starting", async ({ page, events }) => {
            await sleep(100);
            events.length = 0;
            page.dz.control.pause();
            await settle();
            assert.equal(operations(events).length, 1, "one copy reports it");
        }, { twice: true }),
    ]);
});

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import test from "node:test";

const adapterPath = new URL("../src/adapters/spotify.js", import.meta.url);
const matcherPath = new URL("../src/adapters/matcher.js", import.meta.url);

// Tracks the mock Spotify catalogue knows, by URI.
const CATALOG = {
    "spotify:track:current": { title: "Current Song", artist: "Artist One", isrc: "ISRC0000001" },
    "spotify:track:a": { title: "Song A", artist: "Artist A", isrc: "ISRC000000A" },
    "spotify:track:b": { title: "Song B", artist: "Artist B", isrc: "ISRC000000B" },
    "spotify:track:c": { title: "Song C", artist: "Artist C", isrc: "ISRC000000C" },
    // Found only by its ISRC: the title differs from what other services call it.
    "spotify:track:feat": { title: "Duet (feat. Guest)", artist: "Artist D", isrc: "ISRC000000D" },
    // Spotify's own names carry remaster tags; other services' don't.
    "spotify:track:hotel": { title: "Hotel California - 2013 Remaster", artist: "Eagles", isrc: "ISRC00000HC" },
};
const DURATION_MS = 180_000;

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

/**
 * A model of Spotify's player as observed live:
 * - the state only changes with an `update` event, a moment after a call,
 * - the queue is written as a whole against a revision,
 * - the state lists at most 50 upcoming items,
 * - pause while paused / resume while playing are refused,
 * - when the queue runs out it returns to the context's track, paused.
 */
function createSpotify() {
    let uidCounter = 0;
    const listeners = { update: new Set(), queue_update: new Set() };
    const calls = [];
    const model = {
        current: null,
        contextHead: null,
        next: [],
        revision: 1n,
        isPaused: true,
        positionMs: 0,
        playbackId: 0,
        shuffle: false,
        repeat: 0,
        autoPlay: true,
        refuseNextQueueWrite: false,
        // Verified live: a play changes the queue's revision, and the queue
        // shows it only with one of the next updates (40-110 ms later).
        queueLagsAfterPlay: false,
        // Verified live (1.3.13): after a play only the first three queued
        // songs show, and the rest come back about 290 ms later, behind
        // whatever was written meanwhile.
        shortQueueAfterPlay: false,
        // Verified live: after a queue write the revision changes (here:
        // to another value) while state and queue still show the old items;
        // the new items follow a moment later.
        stateLagsAfterQueueWrite: false,
        // An advertisement plays (accounts without a subscription). From
        // Spotify's code, not seen live: the item is `type: "ad"` with a
        // `spotify:ad:` URI, and plays and skips are refused meanwhile.
        ad: false,
        // The song just skipped to still shows as the next one too.
        showsCurrentTwice: false,
        contextUri: "spotify:playlist:first",
        queueLimit: 80,
        hiddenList: [],
        // The next play is refused and an advertisement starts instead.
        adOnNextPlay: false,
    };
    let state = null;
    let internal = { queueRevision: 1n, track: null, nextTracks: [], prevTracks: [] };

    const internalTrack = (uri, provider, uid = `${provider === "queue" ? "q" : "c"}${++uidCounter}`) => ({
        contextTrack: {
            uri,
            uid,
            metadata: {
                title: CATALOG[uri].title,
                artist_name: CATALOG[uri].artist,
                album_title: "Album",
                duration: String(DURATION_MS),
            },
        },
        removed: [],
        blocked: [],
        provider,
    });
    const decorated = track => ({
        type: "track",
        uri: track.contextTrack.uri,
        uid: track.contextTrack.uid,
        name: CATALOG[track.contextTrack.uri].title,
        artists: [{ name: CATALOG[track.contextTrack.uri].artist }],
        album: { name: "Album" },
        duration: { milliseconds: DURATION_MS },
        provider: track.provider,
        metadata: {},
    });

    /** Make the model visible, as Spotify does with an update event. */
    function publish({ staleQueue = false, staleState = false } = {}) {
        if (staleState) {
            internal = { ...internal, queueRevision: -model.revision };
            for (const listener of listeners.update) listener({ data: state });
            for (const listener of listeners.queue_update) listener({ data: {} });
            setTimeout(() => publish(), 30);
            return;
        }
        state = {
            timestamp: Date.now(),
            item: model.ad
                ? { type: "ad", uri: "spotify:ad:test", uid: "ad-uid", name: "Advertisement", provider: "ad", metadata: { is_advertisement: "true" } }
                : model.current ? decorated(model.current) : null,
            // With repeat on, Spotify lists what will play: the song itself
            // again and again, every time with the same uid (seen live).
            context: { uri: model.contextUri },
            nextItems: (model.repeat === 2
                ? Array(50).fill(model.current)
                : [...(model.showsCurrentTwice ? [model.current] : []), ...model.next].slice(0, 50)).map(decorated),
            previousItems: [],
            isPaused: model.current ? model.isPaused : false,
            isBuffering: false,
            positionAsOfTimestamp: model.positionMs,
            duration: model.current ? DURATION_MS : 0,
            shuffle: model.shuffle,
            repeat: model.repeat,
            playbackId: `playback-${model.playbackId}`,
        };
        if (staleQueue) setTimeout(() => publish(), 40);
        else internal = { queueRevision: model.revision, track: model.current, nextTracks: [...model.next], prevTracks: [] };
        for (const listener of listeners.update) listener({ data: state });
        for (const listener of listeners.queue_update) listener({ data: {} });
    }
    const later = (change, options) => new Promise(resolve => setTimeout(() => {
        change();
        publish(options);
        resolve();
    }, 5));

    const contextPlayer = {
        async play(request) {
            const { context, options } = request.preparePlayRequest;
            if (model.adOnNextPlay || model.ad) {
                model.adOnNextPlay = false;
                calls.push({ play: "refused" });
                later(() => { model.ad = true; model.isPaused = false; });
                return { error: 1, reasons: "ad_disallow" };
            }
            calls.push({ play: context.uri, paused: Boolean(options.initiallyPaused), seekTo: Number(options.seekTo?.value ?? 0) });
            later(() => {
                model.current = internalTrack(context.uri, "context", `ctx:${context.uri}`);
                model.contextHead = model.current;
                model.contextUri = context.uri;
                model.isPaused = Boolean(options.initiallyPaused);
                model.positionMs = Number(options.seekTo?.value ?? 0);
                model.playbackId += 1;
                if (model.queueLagsAfterPlay) model.revision += 1n;
                if (model.shortQueueAfterPlay && model.next.length > 3) {
                    const rest = model.next.splice(3);
                    model.revision += 1n;
                    setTimeout(() => spotify.act(() => {
                        model.next.push(...rest);
                        model.revision += 1n;
                    }), 60);
                }
            }, { staleQueue: model.queueLagsAfterPlay });
            return { error: 0, reasons: "" };
        },
        async setQueue({ nextTracks, queueRevision }) {
            if (model.refuseNextQueueWrite || queueRevision !== model.revision) {
                model.refuseNextQueueWrite = false;
                calls.push({ setQueue: "refused" });
                return { error: 3, reasons: "" };
            }
            // The adapter's arrays belong to its own script context.
            calls.push({ setQueue: Array.from(nextTracks, track => track.contextTrack.uri) });
            if (nextTracks.length > 80) {
                // Like Spotify: no more than 80 queued.
                calls.push({ setQueue: "too long" });
                return { error: 3, reasons: "queue_limit" };
            }
            later(() => {
                model.next = Array.from(nextTracks, track => track.contextTrack.uid
                    ? track
                    : internalTrack(track.contextTrack.uri, "queue"));
                // Verified live: without an error, what's over the limit goes.
                model.next.splice(model.queueLimit);
                // And what a full queue had hidden of a list shows again.
                model.next.push(...model.hiddenList.splice(0));
                model.revision += 1n;
            }, { staleState: model.stateLagsAfterQueueWrite });
            return { error: 0, reasons: "" };
        },
        async stop() {
            calls.push({ stop: true });
            later(() => {
                model.current = null;
                model.next = [];
                model.revision += 1n;
            });
            return { error: 0, reasons: "" };
        },
    };

    const player = {
        _contextPlayer: contextPlayer,
        _defaultFeatureVersion: "test",
        _queue: { getInternalQueue: () => internal },
        getState: () => state,
        getQueue: () => ({ queued: [], nextUp: [] }),
        getEvents: () => ({
            addListener(type, listener) {
                listeners[type]?.add(listener);
                return () => listeners[type]?.delete(listener);
            },
        }),
        async pause() {
            if (model.isPaused) throw new Error("Command failed with code '1' and reasons 'already_paused'");
            calls.push({ pause: true });
            await later(() => { model.isPaused = true; });
        },
        async resume() {
            if (!model.isPaused) throw new Error("Command failed with code '1' and reasons 'not_paused'");
            calls.push({ resume: true });
            await later(() => { model.isPaused = false; });
        },
        async seekTo(positionMs) {
            calls.push({ seek: positionMs });
            await later(() => { model.positionMs = positionMs; });
        },
        async skipToNext() {
            calls.push({ skipToNext: true });
            await later(() => spotify.advance());
        },
        async skipToPrevious() {},
        async setShuffle(value) {
            calls.push({ setShuffle: value });
            await later(() => { model.shuffle = value; });
        },
        async setRepeat(value) {
            calls.push({ setRepeat: value });
            await later(() => { model.repeat = value; });
        },
    };

    const autoPlayWatchers = new Set();
    const settings = {
        autoPlay: {
            getValue: async () => model.autoPlay,
            setValue: async value => {
                calls.push({ setAutoPlay: value });
                model.autoPlay = value;
                // Spotify calls back a little later, and not on subscribing.
                setTimeout(() => autoPlayWatchers.forEach(watcher => watcher(value)), 20);
            },
            subValue(watcher) {
                autoPlayWatchers.add(watcher);
                return () => autoPlayWatchers.delete(watcher);
            },
        },
    };

    const searches = [];
    /** Mimics the shape of Spotify's `searchTracks` GraphQL response. */
    async function graphql(operation, variables) {
        assert.equal(operation.name, "searchTracks");
        searches.push(variables.searchTerm);
        const isrc = variables.searchTerm.match(/^isrc:(.+)$/)?.[1];
        const items = Object.entries(CATALOG)
            // Like the real search, the title without its " - …" tag is enough.
            .filter(([, track]) => isrc ? track.isrc === isrc : variables.searchTerm.includes(track.title.split(" - ")[0]))
            .map(([uri, track]) => ({
                item: {
                    data: {
                        __typename: "Track",
                        uri,
                        name: track.title,
                        artists: { items: [{ profile: { name: track.artist } }] },
                        albumOfTrack: { name: "Album" },
                        duration: { totalMilliseconds: DURATION_MS },
                        playability: { playable: true },
                    },
                },
            }));
        return { data: { searchV2: { tracksV2: { items } } } };
    }

    // The song radio on Spotify's API host (verified live): title, main
    // artist, album and art, no length. Signed only through `@webgate/`.
    const transport = {
        requests: [],
        async request(url) {
            transport.requests.push(url);
            if (!url.startsWith("@webgate/radio-apollo/v3/stations/")) return { status: 401, body: "" };
            const station = ["spotify:track:b", "spotify:track:c"].map(uri => ({
                uri,
                metadata: { title: CATALOG[uri].title, artist_name: CATALOG[uri].artist, album_title: "Album", image_url: "spotify:image:abc" },
            }));
            return { status: 200, body: { tracks: station } };
        },
    };

    const spotify = {
        player,
        graphql,
        transport,
        settings,
        calls,
        searches,
        model,
        publish,
        /** What the user (or Spotify itself) does, followed by an update. */
        async act(change) {
            change(model);
            publish();
        },
        /** The current track ends, or the user skips. */
        advance() {
            model.playbackId += 1;
            model.positionMs = 0;
            if (model.next.length) {
                model.current = model.next.shift();
                model.revision += 1n;
            } else {
                // Verified live: back to the context's track, paused.
                model.current = model.contextHead;
                model.isPaused = true;
            }
        },
        /**
         * The user plays a list. Verified live: queued songs stay, ahead of
         * the rest of it.
         */
        userPlaysList(contextUri, uris) {
            return spotify.act(now => {
                const [first, ...rest] = uris.map(uri => internalTrack(uri, "context"));
                now.current = first;
                now.contextHead = first;
                now.contextUri = contextUri;
                now.next = now.next.filter(track => track.provider === "queue");
                if (now.next.length >= 79) now.hiddenList = rest;
                else now.next.push(...rest);
                now.positionMs = 0;
                now.isPaused = false;
                now.playbackId += 1;
                now.revision += 1n;
            });
        },
        userQueues(uri) {
            return spotify.act(now => {
                now.next.push(internalTrack(uri, "queue"));
                now.revision += 1n;
            });
        },
        internalTrack,
    };

    // Start with one track playing from a playlist.
    model.current = internalTrack("spotify:track:current", "context");
    model.contextHead = model.current;
    model.isPaused = false;
    model.positionMs = 1_000;
    publish();
    return spotify;
}

// Verified live (TIDAL): while a Chromium page is hidden and silent, its
// timers run once a second. Spotify's own player is native and isn't.
const backgroundSetTimeout = (callback, ms, ...args) => setTimeout(callback, Math.max(1_000, ms ?? 0), ...args);

async function loadAdapter(setup, { pageSetTimeout = setTimeout } = {}) {
    const spotify = createSpotify();
    setup?.(spotify);
    const events = [];
    let randomId = 0;

    // The adapter finds Spotify's service registry on a React fiber prop.
    const registry = {
        _map: new Map([
            [Symbol("PlayerAPI"), { instance: spotify.player }],
            [Symbol("GraphQLLoader"), { instance: spotify.graphql }],
            [Symbol("SettingsAPI"), { instance: spotify.settings }],
            [Symbol("Transport"), { instance: spotify.transport }],
        ]),
    };
    const element = {
        __reactFiber$mock: { memoizedProps: { platform: { getRegistry: () => registry } }, return: null },
    };

    const context = vm.createContext({
        window: {},
        document: { querySelectorAll: () => [element] },
        location: { origin: "https://xpui.app.spotify.com" },
        fetch: async () => ({ ok: false }),
        URL,
        performance: { now: () => Date.now() },
        crypto: { randomUUID: () => `generated-${++randomId}` },
        setTimeout: pageSetTimeout,
        clearTimeout,
        console: { info() {}, log() {}, warn() {}, error() {} },
    });
    context.window.__jamEvent = payload => events.push(JSON.parse(payload));

    // The shared matcher goes ahead, as Attune injects it.
    const source = `${await readFile(matcherPath, "utf8")}\n;\n${await readFile(adapterPath, "utf8")}`;
    const script = new vm.Script(source, { filename: fileURLToPath(adapterPath) });
    const bridge = await script.runInContext(context);

    return { bridge, spotify, events, window: context.window };
}

const entry = (entryId, uri, extra = {}) => ({
    entryId,
    track: { title: CATALOG[uri].title, artists: [CATALOG[uri].artist], ...extra },
});
const ghost = entryId => ({ entryId, track: { title: "Ghost Song", artists: ["Nobody"] } });

function playback(isPlaying = true, positionMs = 0) {
    return { isPlaying, positionMs, positionCapturedAtMs: Date.now() };
}

const entryIds = state => Array.from(state.queue, item => item.entryId);
const operations = events => events.filter(event => event.type === "Operation").map(event => event.data);
// Local changes are reported after a short debounce.
const settle = () => sleep(250);

async function loadSession(bridge, uris = ["a", "b", "c"], play = playback()) {
    return bridge.applySnapshot({
        queue: uris.map(name => entry(`session-${name}`, `spotify:track:${name}`)),
        currentEntryId: `session-${uris[0]}`,
        playback: play,
    });
}

test("Spotify adapter exposes the shared bridge API", async () => {
    const { bridge, events, window } = await loadAdapter();

    assert.equal(bridge.version, 1);
    assert.equal(window.__ATTUNE_BRIDGE_V1__, bridge);
    assert.ok(events.some(event => event.type === "Ready"));

    const state = bridge.getState();
    assert.equal(state.queue.length, 1);
    assert.equal(state.queue[0].track.title, "Current Song");
    assert.deepEqual([...state.queue[0].track.artists], ["Artist One"]);
    assert.equal(state.queue[0].track.durationMs, DURATION_MS);
    assert.equal(state.currentEntryId, state.queue[0].entryId);
    assert.equal(state.playback.isPlaying, true);

    const outcome = await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.equal(bridge.getState().playback.isPlaying, false);

    await bridge.dispose();
    assert.equal(window.__ATTUNE_BRIDGE_V1__, undefined);
});

test("Spotify reports playlist items and the whole queue, but not recommendations", async () => {
    const { bridge } = await loadAdapter(spotify => {
        const { model, internalTrack } = spotify;
        model.next = [
            internalTrack("spotify:track:a", "queue"),
            ...Array.from({ length: 60 }, () => internalTrack("spotify:track:b", "context")),
            internalTrack("spotify:track:c", "autoplay"),
        ];
        spotify.publish();
    });

    const state = bridge.getState();
    assert.equal(state.queue.length, 62, "current + 1 queued + 60 playlist items; the state alone lists 50");
    assert.equal(new Set(entryIds(state)).size, 62, "every occurrence has its own entry ID");
    assert.equal(state.queue.at(-1).track.title, "Song B");
    assert.deepEqual([...state.queue.at(-1).track.artists], ["Artist B"]);
});

test("Spotify skips upcoming tracks it cannot find and reports them", async () => {
    const { bridge, spotify } = await loadAdapter();

    const outcome = await bridge.applySnapshot({
        queue: [entry("session-a", "spotify:track:a"), ghost("session-ghost"), entry("session-b", "spotify:track:b")],
        currentEntryId: "session-a",
        playback: playback(),
    });

    assert.deepEqual([...outcome.unavailableEntryIds], ["session-ghost"]);
    assert.deepEqual(spotify.calls, [
        { play: "spotify:track:a", paused: false, seekTo: 0 },
        { setQueue: ["spotify:track:b"] },
    ]);
    assert.deepEqual(
        entryIds(bridge.getState()),
        ["session-a", "session-b"],
        "loaded entries keep their session IDs even after a skipped one",
    );
});

test("Spotify rejects an unplayable current track with a structured error and changes nothing", async () => {
    const { bridge, spotify } = await loadAdapter();

    await assert.rejects(
        bridge.applySnapshot({
            queue: [ghost("session-ghost"), entry("session-a", "spotify:track:a")],
            currentEntryId: "session-ghost",
            playback: playback(),
        }),
        error => {
            assert.equal(error.code, "trackUnavailable");
            assert.deepEqual([...error.details.entryIds], ["session-ghost"]);
            assert.match(error.message, /No matching Spotify recording found for "Ghost Song"/);
            return true;
        },
    );
    assert.deepEqual(spotify.calls, [], "Spotify must not be touched");
    assert.deepEqual(spotify.searches, ["Ghost Song Nobody"], "the rest isn't looked up once the current song is missing");
});

test("Spotify looks a track up by ISRC first", async () => {
    const { bridge, spotify } = await loadAdapter();

    // Another service calls this track "Duet"; only the ISRC and artist agree.
    const outcome = await bridge.applySnapshot({
        queue: [{ entryId: "session-duet", track: { title: "Duet", artists: ["Artist D"], isrc: "ISRC000000D" } }],
        currentEntryId: "session-duet",
        playback: playback(),
    });

    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.deepEqual(spotify.searches, ["isrc:ISRC000000D"]);
    assert.equal(bridge.getState().queue[0].track.title, "Duet (feat. Guest)");
});

test("Spotify matches titles that differ only in a featured artist", async () => {
    const { bridge } = await loadAdapter();

    const outcome = await bridge.applySnapshot({
        queue: [{ entryId: "session-duet", track: { title: "Duet (feat. Guest)", artists: ["Artist D"] } }],
        currentEntryId: "session-duet",
        playback: playback(),
    });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.deepEqual(entryIds(bridge.getState()), ["session-duet"]);
});

test("Joining a paused session loads the track paused at the session's position", async () => {
    const { bridge, spotify, events } = await loadAdapter();

    await loadSession(bridge, ["a", "b"], playback(false, 42_000));

    assert.deepEqual(spotify.calls[0], { play: "spotify:track:a", paused: true, seekTo: 42_000 });
    assert.ok(!spotify.calls.some(call => call.resume || call.pause || call.seek), "no correcting afterwards");
    const state = bridge.getState();
    assert.equal(state.playback.isPlaying, false);
    assert.equal(state.playback.positionMs, 42_000);
    await settle();
    assert.deepEqual(operations(events), []);
});

test("Queue edits keep the current track playing", async () => {
    const { bridge, spotify } = await loadAdapter();
    await loadSession(bridge);
    spotify.calls.length = 0;

    await bridge.applyOperation({ type: "queue.insert", index: 1, entry: entry("session-new", "spotify:track:current") });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-new", "session-b", "session-c"]);

    await bridge.applyOperation({ type: "queue.move", entryId: "session-c", toIndex: 1 });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-c", "session-new", "session-b"]);

    await bridge.applyOperation({ type: "queue.remove", entryId: "session-new" });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-c", "session-b"]);

    await bridge.applyOperation({
        type: "queue.replace",
        currentEntryId: "session-a",
        entries: [entry("session-a", "spotify:track:a"), entry("session-b", "spotify:track:b")],
    });
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b"]);

    assert.ok(spotify.calls.every(call => call.setQueue), "only queue writes: the track was never restarted");
    assert.deepEqual(spotify.searches.filter(term => term.includes("Song B")).length, 1, "queued tracks aren't searched again");
});

test("A refused queue write is retried with the new revision", async () => {
    const { bridge, spotify } = await loadAdapter();
    await loadSession(bridge, ["a", "b"]);
    spotify.calls.length = 0;
    spotify.model.refuseNextQueueWrite = true;

    await bridge.applyOperation({ type: "queue.remove", entryId: "session-b" });

    assert.deepEqual(spotify.calls, [{ setQueue: "refused" }, { setQueue: [] }]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a"]);
});

test("Advancing skips to the next track; an advance Spotify already made is left alone", async () => {
    const { bridge, spotify } = await loadAdapter();
    await loadSession(bridge);
    spotify.calls.length = 0;

    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true });
    assert.deepEqual(spotify.calls, [{ skipToNext: true }]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-b", "session-c"]);

    // Every client reports the same song end.
    spotify.calls.length = 0;
    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 200, isPlaying: true });
    assert.deepEqual(spotify.calls, []);
});

test("A song shown as current and next at once isn't an edit", async () => {
    // Seen live (2026-12-10): about a second after following someone's
    // Next, Spotify's user "moved" the new song to where it already was.
    const { bridge, spotify, events } = await loadAdapter();
    await loadSession(bridge);
    await settle();
    events.length = 0;
    const advance = spotify.advance;
    spotify.advance = () => {
        advance();
        spotify.model.showsCurrentTwice = true;
        setTimeout(() => spotify.act(model => { model.showsCurrentTwice = false; }), 600);
    };

    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true });
    assert.deepEqual(entryIds(bridge.getState()), ["session-b", "session-c"]);
    await sleep(1_000);
    assert.deepEqual(operations(events), []);
});

test("A song Spotify shows while moving on for someone else's song end is published", async () => {
    // Seen live: Spotify's own "Add to queue" with a long list showed 80
    // of it, and one more each time a song ended. Moving on for another
    // listener's song end, that one went unreported.
    const { bridge, spotify, events } = await loadAdapter();
    await loadSession(bridge, ["a", "b"]);
    await settle();
    events.length = 0;
    const advance = spotify.advance;
    spotify.advance = () => {
        advance();
        spotify.model.next.push(spotify.internalTrack("spotify:track:c", "queue"));
    };

    await bridge.applyOperation({ type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true });
    await sleep(500);
    const published = operations(events);
    assert.equal(published.length, 1, JSON.stringify(published));
    assert.equal(published[0].type, "queue.insert");
    assert.equal(published[0].index, 1);
    assert.equal(published[0].entry.track.title, "Song C");
    assert.equal(bridge.getState().queue.length, 2);

    // Nothing more once it is in the session.
    await settle();
    assert.equal(operations(events).length, 1);
});

test("An empty session queue unloads Spotify's track", async () => {
    const { bridge, spotify } = await loadAdapter();

    await bridge.applySnapshot({ queue: [], currentEntryId: null, playback: playback(false) });

    assert.deepEqual(spotify.calls, [{ stop: true }]);
    const state = bridge.getState();
    assert.deepEqual([...state.queue], []);
    assert.equal(state.currentEntryId, null);
    assert.equal(state.playback.isPlaying, false);
});

test("Spotify publishes local changes but not the effects of a remote apply", async () => {
    const { bridge, spotify, events } = await loadAdapter();

    await loadSession(bridge);
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 60_000 });
    await settle();
    assert.deepEqual(operations(events), []);

    // Positive control: the user resumes and seeks in Spotify.
    await sleep(300);
    await spotify.act(model => { model.isPaused = false; });
    await settle();
    await spotify.act(model => { model.positionMs = 5_000; });
    await settle();
    assert.deepEqual(operations(events), [
        { type: "playback.setPlaying", isPlaying: true },
        { type: "playback.seek", entryId: "session-a", positionMs: 5_000 },
    ]);
});

test("The user's queue edits are published as small operations", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await loadSession(bridge);
    await sleep(400);

    await spotify.userQueues("spotify:track:current");
    await settle();
    const [insert] = operations(events);
    assert.equal(insert.type, "queue.insert");
    assert.equal(insert.index, 3);
    assert.equal(insert.entry.track.title, "Current Song");

    events.length = 0;
    await spotify.act(model => {
        model.next.splice(0, 1);
        model.revision += 1n;
    });
    await settle();
    assert.deepEqual(operations(events), [{ type: "queue.remove", entryId: "session-b" }]);

    events.length = 0;
    await spotify.act(model => {
        model.next.reverse();
        model.revision += 1n;
    });
    await settle();
    // Swapping two entries is one move; either entry describes it.
    assert.deepEqual(operations(events), [{ type: "queue.move", entryId: "session-c", toIndex: 2 }]);
});

test("A pause or play pressed in Spotify around someone else's change is shared", async () => {
    // Seen live (2026-12-30): a pause right before a seek in TIDAL was lost,
    // and the session played on.
    const seek = { type: "playback.seek", entryId: "session-a", positionMs: 60_000 };
    const insert = { type: "queue.insert", index: 1, entry: entry("session-new", "spotify:track:c") };
    for (const [playing, operation, afterMs] of [
        [true, seek, -100], [true, seek, 5], [true, seek, 120], [true, seek, 280], [false, seek, -100],
        [false, seek, 120], [true, insert, -100], [true, insert, 120],
        // Pressed again right after someone else's pause.
        [true, { type: "playback.setPlaying", isPlaying: false }, 120],
    ]) {
        const { bridge, spotify, events } = await loadAdapter();
        await loadSession(bridge, ["a", "b", "c"], playback(playing, 5_000));
        await sleep(600);
        events.length = 0;
        const pressed = operation.type === "playback.setPlaying" ? !operation.isPlaying : !playing;
        const press = () => spotify.act(model => { model.isPaused = !pressed; });
        if (afterMs < 0) {
            await press();
            await sleep(-afterMs - 30);
            await bridge.applyOperation(operation);
        } else {
            const applied = bridge.applyOperation(operation);
            await sleep(afterMs);
            await press();
            await applied;
        }
        await sleep(900);
        const label = `${operation.type} ${afterMs} ms, ${pressed ? "play" : "pause"}`;
        assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: pressed }], label);
        assert.equal(bridge.getState().playback.isPlaying, pressed, label);
    }
});

test("The session's own play and pause aren't shared as Spotify's, also when refused", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await loadSession(bridge);
    await sleep(600);
    events.length = 0;
    for (const isPlaying of [false, true, false]) {
        await bridge.applyOperation({ type: "playback.setPlaying", isPlaying });
        await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 30_000 });
        await sleep(700);
    }
    // Someone's pause just as the user presses pause too.
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
    await sleep(700);
    await spotify.act(model => { model.isPaused = true; });
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
    await sleep(700);
    assert.deepEqual(operations(events), []);
    // Spotify doesn't start: that's for the runtime, not the user's pause.
    for (const resume of [async () => { throw new Error("refused"); }, async () => {}]) {
        spotify.player.resume = resume;
        await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true }).catch(() => {});
        await sleep(700);
        assert.deepEqual(operations(events), []);
    }
});

test("A song end is an advance; the end of the queue is only a pause", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await loadSession(bridge, ["a", "b"]);
    await sleep(400);

    await spotify.act(() => spotify.advance());
    await settle();
    assert.deepEqual(operations(events), [
        { type: "playback.advance", targetEntryId: "session-b", positionMs: 0, isPlaying: true },
    ]);

    // The last track plays to its end: Spotify returns to the track the
    // context started with, paused. That isn't the user choosing a song.
    events.length = 0;
    await spotify.act(model => { model.positionMs = DURATION_MS - 1_000; });
    await settle();
    events.length = 0;
    await spotify.act(() => spotify.advance());
    await settle();
    assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: false }]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-b"], "the finished entry stays current");

    // Resuming there plays that other track: now it is the user's choice.
    events.length = 0;
    await spotify.act(model => { model.isPaused = false; });
    await settle();
    const [replace] = operations(events);
    assert.equal(replace.type, "queue.replace");
    assert.equal(replace.entries[0].track.title, "Song A");
    assert.notEqual(replace.currentEntryId, "session-a", "a new occurrence, not the entry that already played");
});

test("Session settings are switched off and put back", async () => {
    const { bridge, spotify, events } = await loadAdapter(now => {
        now.model.shuffle = true;
        now.model.repeat = 1;
        now.publish();
    });

    const previous = await bridge.prepareForSession();
    assert.deepEqual({ ...previous }, { shuffle: true, repeat: 1, autoPlay: true });
    assert.equal(spotify.model.shuffle, false);
    assert.equal(spotify.model.repeat, 0);
    assert.equal(spotify.model.autoPlay, true, "autoplay is only read");

    await bridge.restoreAfterSession(previous);
    assert.equal(spotify.model.shuffle, true);
    assert.equal(spotify.model.repeat, 1);
    assert.equal(spotify.model.autoPlay, true);

    await settle();
    assert.deepEqual(operations(events), []);
});

test("During a session, repeat is reported and shuffle's order shared, and both go off again", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await loadSession(bridge);
    await sleep(400);
    events.length = 0;

    // The user presses repeat in Spotify.
    await spotify.act(model => { model.repeat = 1; });
    await sleep(500);
    assert.deepEqual(operations(events), [{ type: "playback.setRepeat", mode: "one" }]);
    assert.equal(spotify.model.repeat, 0, "Spotify's own repeat is off again");

    // The user presses shuffle: Spotify reorders what comes next.
    events.length = 0;
    await spotify.act(model => { model.shuffle = true; model.next.reverse(); });
    await sleep(1_500);
    const ops = operations(events);
    assert.ok(ops.length > 0 && ops.every(op => op.type.startsWith("queue.")), JSON.stringify(ops));
    assert.equal(spotify.model.shuffle, false, "Spotify's shuffle is off again");
    assert.deepEqual(
        entryIds(bridge.getState()).slice(1),
        ["session-c", "session-b"],
        "the shuffled order stays",
    );
});

test("Repeat-one's list of the same song isn't shared, a song started with it is", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await loadSession(bridge);
    await sleep(400);
    events.length = 0;

    await spotify.act(model => { model.repeat = 2; });
    await sleep(800);
    assert.deepEqual(operations(events), [{ type: "playback.setRepeat", mode: "one" }]);
    assert.equal(spotify.model.repeat, 0);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b", "session-c"]);

    // Seen live (2026-12-10): a song started at that moment was undone.
    events.length = 0;
    await spotify.act(model => {
        model.current = spotify.internalTrack("spotify:track:feat", "context");
        model.contextHead = model.current;
        model.next = [spotify.internalTrack("spotify:track:hotel", "context")];
        model.revision += 1n;
        model.repeat = 2;
    });
    await sleep(800);
    const [repeat, replace, ...more] = operations(events);
    assert.deepEqual(repeat, { type: "playback.setRepeat", mode: "one" });
    assert.equal(replace?.type, "queue.replace");
    assert.deepEqual(Array.from(replace.entries, item => item.track.title),
        ["Duet (feat. Guest)", "Hotel California - 2013 Remaster"]);
    assert.deepEqual(more, []);
});

test("A queue longer than Spotify's 79 keeps the rest and refills as songs play", async () => {
    const names = Array.from({ length: 95 }, (_, i) => `t${i}`);
    for (const [i, name] of names.entries()) {
        CATALOG[`spotify:track:${name}`] ??= { title: `Long ${i}`, artist: "Artist L", isrc: `ISRCLONG${String(i).padStart(4, "0")}` };
    }
    const { bridge, spotify } = await loadAdapter();
    await loadSession(bridge, names);
    await settle();
    assert.equal(spotify.model.next.length, 79, "Spotify holds 79");
    assert.equal(bridge.getState().queue.length, 95, "the adapter still shows the whole session queue");

    // 25 songs play: Spotify is down to 55, under the refill mark.
    await spotify.act(model => { model.next.splice(0, 25); });
    await sleep(800);
    assert.equal(spotify.model.next.length, 69, "refilled with the 14 that were waiting");
    assert.equal(bridge.getState().queue.length, 70);
});

test("A shuffle press that leaves queued songs alone shuffles them here and shares the order", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    for (const name of ["d", "e"]) {
        CATALOG[`spotify:track:${name}`] ??= { title: `Song ${name.toUpperCase()}`, artist: "Artist", isrc: `ISRC00000${name.toUpperCase()}X` };
    }
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b", "c", "d", "e"]);
    await sleep(400);
    events.length = 0;

    // Like live Spotify with queued songs: the flag, and no reorder.
    await spotify.act(model => { model.shuffle = true; });
    await sleep(2_000);
    const replaces = operations(events).filter(op => op.type === "queue.replace");
    assert.equal(replaces.length, 1, JSON.stringify(operations(events)));
    assert.equal(spotify.model.shuffle, false, "Spotify's shuffle is off again");
    assert.deepEqual(
        Array.from(entryIds(bridge.getState())),
        Array.from(replaces[0].entries, entry => entry.entryId),
        "Spotify plays the order that was shared",
    );
});

test("Settling after attaching pauses Spotify", async () => {
    const { bridge, spotify, events } = await loadAdapter();

    await bridge.settle({ pause: true });

    assert.equal(spotify.model.isPaused, true);
    await settle();
    assert.deepEqual(operations(events), []);
});

test("Waits follow Spotify's events, also while the page's timers run once a second", async () => {
    const { bridge, spotify, events } = await loadAdapter(undefined, { pageSetTimeout: backgroundSetTimeout });

    let started = Date.now();
    await loadSession(bridge, ["a", "b"], playback(false, 42_000));
    const joinMs = Date.now() - started;
    started = Date.now();
    await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: true });
    await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 60_000 });
    await bridge.applyOperation({ type: "queue.remove", entryId: "session-b" });
    const editsMs = Date.now() - started;

    // Polling would take a second per check here.
    assert.ok(joinMs < 500, `paused join took ${joinMs} ms`);
    assert.ok(editsMs < 500, `three edits took ${editsMs} ms`);
    assert.equal(spotify.model.isPaused, false);
    assert.equal(spotify.model.positionMs, 60_000);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a"]);
    await sleep(1_300);
    assert.deepEqual(operations(events), []);
});

test("Updates that go on after a remote change aren't published as the user's", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await loadSession(bridge);
    await settle();

    // Spotify keeps sending updates for a while after an action, closer
    // together than the debounce, so the comparison only runs after the
    // suppression window. It must compare with what the change produced.
    const burst = setInterval(() => spotify.publish(), 100);
    try {
        await bridge.applyOperation({ type: "playback.setPlaying", isPlaying: false });
        await bridge.applyOperation({ type: "queue.remove", entryId: "session-c" });
        await sleep(1_200);
    } finally {
        clearInterval(burst);
    }
    await settle();
    assert.deepEqual(operations(events), []);

    // Positive control: the user resumes in Spotify.
    await spotify.act(model => { model.isPaused = false; });
    await settle();
    assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: true }]);
});

test("A queue write refused right after a play waits for the new revision, not a timer", async () => {
    const { bridge, spotify, events } = await loadAdapter(spotify => {
        spotify.model.queueLagsAfterPlay = true;
    }, { pageSetTimeout: backgroundSetTimeout });

    const started = Date.now();
    await loadSession(bridge, ["a", "b", "c"], playback(false, 30_000));
    const joinMs = Date.now() - started;

    const writes = spotify.calls.filter(call => call.setQueue);
    assert.equal(writes[0].setQueue, "refused", "the first write meets the play's new revision");
    assert.deepEqual(writes[1].setQueue, ["spotify:track:b", "spotify:track:c"]);
    assert.ok(joinMs < 500, `paused join took ${joinMs} ms`);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b", "session-c"]);
    await sleep(1_300);
    assert.deepEqual(operations(events), []);
});

test("Songs Spotify hides for a moment after a play aren't queued twice", async () => {
    const { bridge, spotify, events } = await loadAdapter(spotify => {
        spotify.model.shortQueueAfterPlay = true;
    });
    await loadSession(bridge, ["a", "b", "c", "current", "feat", "hotel"]);
    await settle();

    // "Play now": the song after the current one starts.
    await bridge.applyOperation({ type: "queue.remove", entryId: "session-a" });
    await sleep(150);

    const left = ["session-b", "session-c", "session-current", "session-feat", "session-hotel"];
    assert.deepEqual(entryIds(bridge.getState()), left);
    await settle();
    assert.deepEqual(operations(events), []);
});

test("Rewriting the same songs as new entries waits for Spotify's new items", async () => {
    const { bridge, spotify, events } = await loadAdapter(spotify => {
        spotify.model.stateLagsAfterQueueWrite = true;
    }, { pageSetTimeout: backgroundSetTimeout });
    await loadSession(bridge, ["a", "b", "c"]);
    await sleep(1_300);
    const oldUids = spotify.model.next.map(track => track.contextTrack.uid);

    // New entries for songs that are already queued: Spotify shows the
    // same songs, still with the old items, until it has taken the write.
    await bridge.applyOperation({
        type: "queue.replace",
        entries: [
            entry("session-a", "spotify:track:a"),
            entry("session-b2", "spotify:track:b"),
            entry("session-c2", "spotify:track:c"),
        ],
        currentEntryId: "session-a",
    });

    assert.notDeepEqual(spotify.model.next.map(track => track.contextTrack.uid), oldUids, "Spotify made new items");
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b2", "session-c2"]);
    // The debounce runs once a second here, long after the suppression window.
    await sleep(1_500);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b2", "session-c2"]);
    assert.deepEqual(operations(events), []);
});

test("A removal counts once the state shows it, not when the queue's revision changes", async () => {
    const { bridge, spotify, events } = await loadAdapter(spotify => {
        spotify.model.stateLagsAfterQueueWrite = true;
    }, { pageSetTimeout: backgroundSetTimeout });
    await loadSession(bridge, ["a", "b", "c"]);
    await sleep(1_300);

    await bridge.applyOperation({ type: "queue.remove", entryId: "session-c" });

    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b"]);
    await sleep(1_500);
    assert.deepEqual(operations(events), []);
});

test("A new queue starts its current song before the rest is looked up", async () => {
    // Songs from other providers have no ISRC: one search each, four at a time.
    let release;
    const held = new Promise(resolve => { release = resolve; });
    const { bridge, spotify } = await loadAdapter(spotify => {
        const search = spotify.graphql;
        spotify.graphql = async (operation, variables) => {
            if (!variables.searchTerm.startsWith("Song A")) await held;
            return search(operation, variables);
        };
    });

    const loading = loadSession(bridge, ["a", "b", "c"]);
    const deadline = Date.now() + 2_000;
    while (!spotify.calls.some(call => call.play) && Date.now() < deadline) await sleep(10);
    assert.equal(spotify.calls[0]?.play, "spotify:track:a", "the current song started while the rest was still being looked up");
    release();
    await loading;
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-b", "session-c"]);
});

test("A replace with a new song starts it where the replace says (protocol 2)", async () => {
    const { bridge, spotify } = await loadAdapter();
    await loadSession(bridge, ["a", "b"]);
    spotify.calls.length = 0;

    await bridge.applyOperation({
        type: "queue.replace",
        entries: [entry("session-c", "spotify:track:c"), entry("session-a2", "spotify:track:a")],
        currentEntryId: "session-c",
        playback: { positionMs: 48_000, isPlaying: false },
    });

    assert.deepEqual(spotify.calls[0], { play: "spotify:track:c", paused: true, seekTo: 48_000 });
    const state = bridge.getState();
    assert.equal(state.currentEntryId, "session-c");
    assert.equal(state.playback.isPlaying, false);
    assert.equal(state.playback.positionMs, 48_000);
});

test("A title without Spotify's remaster tag still finds the remaster", async () => {
    const { bridge } = await loadAdapter();
    const outcome = await bridge.applySnapshot({
        queue: [
            { entryId: "session-a", track: { title: "Song A", artists: ["Artist A"] } },
            // From YouTube Music: no tag, no ISRC.
            { entryId: "session-hotel", track: { title: "Hotel California", artists: ["Eagles"] } },
            { entryId: "session-live", track: { title: "Hotel California (Live)", artists: ["Eagles"] } },
        ],
        currentEntryId: "session-a",
        playback: playback(),
    });
    assert.deepEqual([...outcome.unavailableEntryIds], ["session-live"]);
    assert.deepEqual(entryIds(bridge.getState()), ["session-a", "session-hotel"]);
});

test("Spotify recommends its song radio for autoplay, with lengths from its search", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    const tracks = await bridge.recommend(entry("seed", "spotify:track:a"));
    assert.deepEqual(Array.from(tracks, track => [track.title, track.providerTrackId, track.durationMs]), [
        ["Song B", "spotify:track:b", DURATION_MS],
        ["Song C", "spotify:track:c", DURATION_MS],
    ]);
    assert.ok(spotify.transport.requests[0].startsWith("@webgate/radio-apollo/v3/stations/spotify:track:a?"));
    assert.equal(events.filter(event => event.type === "Operation").length, 0);
});

test("During a session Spotify's autoplay is only followed: its changes are reported", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    const changes = () => events.filter(event => event.type === "Autoplay").map(event => ({ ...event.data }));
    const previous = await bridge.prepareForSession();
    assert.equal(previous.autoPlay, true);
    assert.equal(spotify.model.autoPlay, true);

    // The user switches it off and on in Spotify's settings.
    await spotify.settings.autoPlay.setValue(false);
    await settle();
    await spotify.settings.autoPlay.setValue(true);
    await settle();
    assert.deepEqual(changes(), [{ enabled: false }, { enabled: true }]);
    assert.equal(spotify.calls.filter(call => "setAutoPlay" in call).length, 2, "only the user's own");

    await bridge.restoreAfterSession(previous);
    await spotify.settings.autoPlay.setValue(false);
    await settle();
    assert.equal(changes().length, 2, "not followed after the session");
    assert.equal(spotify.calls.filter(call => "setAutoPlay" in call).length, 3);
});

test("Spotify's own autoplay song after the session's last is paused and not shared", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await settle();
    events.length = 0;

    // Verified live: the current item's provider is then "autoplay".
    spotify.model.current = spotify.internalTrack("spotify:track:c", "autoplay");
    spotify.model.isPaused = false;
    spotify.model.positionMs = 0;
    spotify.publish();
    await settle();
    assert.deepEqual(events.filter(event => event.type === "OwnAutoplay").length, 1);
    assert.deepEqual(operations(events), [], "nothing reaches the session");
    assert.equal(spotify.model.isPaused, true, "paused");
});

test("Switching autoplay in Attune switches Spotify's own, and it's reported like a press", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await bridge.setAutoplay(false);
    await settle();
    assert.equal(spotify.model.autoPlay, false);
    assert.deepEqual(events.filter(event => event.type === "Autoplay").map(event => ({ ...event.data })), [{ enabled: false }]);
});

test("An advertisement is reported as an interruption; nothing during it is the user's or applied", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await loadSession(bridge);
    await settle();
    const interruptions = () => events.filter(event => event.type === "Interruption").map(event => event.data);

    await spotify.act(model => { model.ad = true; });
    await settle();
    assert.deepEqual(interruptions(), [{ active: true, reason: "advertisement" }]);
    assert.equal(bridge.getState().playback.isPlaying, false, "no track is playing");

    // Nothing Spotify does during the advertisement is the user's doing.
    await spotify.act(model => { model.positionMs = 20_000; });
    await settle();
    assert.deepEqual(operations(events), []);

    // A session change meanwhile is left to the rejoin, and the runtime is
    // told again in case it missed the start.
    const before = spotify.calls.length;
    const outcome = await bridge.applyOperation({ type: "playback.seek", entryId: "session-a", positionMs: 30_000 });
    assert.deepEqual([...outcome.unavailableEntryIds], []);
    assert.equal(spotify.calls.length, before, "nothing was asked of Spotify");
    assert.equal(interruptions().length, 2);

    // Spotify goes on with the next song: not a skip by the user.
    await spotify.act(model => {
        model.ad = false;
        spotify.advance();
    });
    await settle();
    assert.deepEqual(interruptions().map(event => event.active), [true, true, false]);
    assert.deepEqual(operations(events), []);

    // Afterwards the user's changes count again.
    await spotify.act(model => { model.isPaused = true; });
    await settle();
    assert.deepEqual(operations(events), [{ type: "playback.setPlaying", isPlaying: false }]);
});

test("An advertisement that starts during a change ends it without an error", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await loadSession(bridge);
    await settle();

    spotify.model.adOnNextPlay = true;
    await bridge.applyOperation({
        type: "queue.replace",
        entries: [entry("session-c", "spotify:track:c")],
        currentEntryId: "session-c",
    });
    await settle();
    assert.ok(spotify.calls.some(call => call.play === "refused"));
    assert.deepEqual(
        events.filter(event => event.type === "Interruption").map(event => event.data.active).slice(0, 1),
        [true],
    );
    assert.deepEqual(operations(events), []);
});

const titles = entries => Array.from(entries, item => item.track.title);

test("A playlist the user starts replaces the session's queue", async () => {
    // Verified live (2026-12-31): everyone heard the playlist's first song,
    // then the old queue, which Spotify plays before the rest of the list.
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b", "c"]);
    await sleep(500);
    events.length = 0;

    await spotify.userPlaysList("spotify:playlist:new", ["spotify:track:current", "spotify:track:a", "spotify:track:c"]);
    await sleep(700);
    const wanted = ["spotify:track:current", "spotify:track:a", "spotify:track:c"].map(uri => CATALOG[uri].title);
    const ops = operations(events);
    assert.deepEqual(ops.map(op => op.type), ["queue.replace"], JSON.stringify(ops));
    assert.deepEqual(titles(ops[0].entries), wanted);
    assert.deepEqual(titles(bridge.getState().queue), wanted, "and Spotify plays the same");
});

test("A single song the user plays keeps the session's queue behind it", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await loadSession(bridge, ["a", "b", "c"]);
    await sleep(500);
    events.length = 0;

    await spotify.userPlaysList("spotify:track:current", ["spotify:track:current"]);
    await sleep(700);
    const ops = operations(events);
    assert.deepEqual(ops.map(op => op.type), ["queue.replace"]);
    assert.deepEqual(titles(ops[0].entries), ["spotify:track:current", "spotify:track:b", "spotify:track:c"].map(uri => CATALOG[uri].title));
});

test("Going back within a playlist keeps songs queued by others", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await spotify.userPlaysList("spotify:playlist:new", ["spotify:track:a", "spotify:track:c"]);
    await spotify.userQueues("spotify:track:b");
    await sleep(700);
    events.length = 0;

    await spotify.act(now => {
        now.next = [...now.next.filter(track => track.provider === "queue"), now.current, ...now.next.filter(track => track.provider !== "queue")];
        now.current = spotify.internalTrack("spotify:track:current", "context");
        now.playbackId += 1;
        now.revision += 1n;
    });
    await sleep(700);
    assert.ok(titles(bridge.getState().queue).includes(CATALOG["spotify:track:b"].title));
});

test("Outside a session, Spotify's own queue is left alone", async () => {
    const { bridge, spotify } = await loadAdapter();
    await loadSession(bridge, ["a", "b"]);
    await sleep(500);
    spotify.calls.length = 0;
    await spotify.userPlaysList("spotify:playlist:new", ["spotify:track:current", "spotify:track:c"]);
    await sleep(700);
    assert.deepEqual(spotify.calls, []);
});

const longSession = bridge => bridge.applySnapshot({
    queue: Array.from({ length: 100 }, (_, index) => entry(`long-${index}`, `spotify:track:${"abc"[index % 3]}`)),
    currentEntryId: "long-0",
    playback: playback(),
});

test("A playlist started behind a full queue, which hides it, still replaces the queue", async () => {
    // Verified live (2026-12-31): behind 80 queued songs Spotify shows none.
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await longSession(bridge);
    await sleep(500);
    events.length = 0;
    await spotify.userPlaysList("spotify:playlist:new", ["spotify:track:current", "spotify:track:a", "spotify:track:c"]);
    await sleep(1_000);
    assert.deepEqual(operations(events).map(op => [op.type, op.entries?.length]), [["queue.replace", 3]]);
    assert.equal(bridge.getState().queue.length, 3);
});

test("A playlist's last song keeps a full queue behind it", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await longSession(bridge);
    await sleep(500);
    events.length = 0;
    await spotify.userPlaysList("spotify:playlist:new", ["spotify:track:current"]);
    await sleep(2_000);
    assert.deepEqual(operations(events).map(op => [op.type, op.entries?.length]), [["queue.replace", 100]]);
});

test("A queue longer than Spotify takes right now is loaded, the rest later", async () => {
    // From a listener's log (2026-12-31): "Out of sync" for good after an
    // advertisement, as Spotify took one song fewer than was written.
    for (const queueLimit of [79, 70]) {
        const { bridge, spotify, events } = await loadAdapter(({ model }) => { model.queueLimit = queueLimit; });
        const outcome = await longSession(bridge);
        assert.deepEqual([...outcome.unavailableEntryIds], []);
        assert.equal(spotify.model.next.length, queueLimit);
        assert.equal(bridge.getState().queue.length, 100, "none is missing for the session");
        await sleep(500);
        assert.deepEqual(operations(events), []);
    }
});

test("A playlist for which Spotify drops the queue itself is shared right away", async () => {
    const { bridge, spotify, events } = await loadAdapter();
    await bridge.prepareForSession();
    await longSession(bridge);
    await sleep(500);
    events.length = 0;
    await spotify.act(now => { now.next = []; });
    await spotify.userPlaysList("spotify:playlist:new", ["spotify:track:current", "spotify:track:a"]);
    await settle();
    assert.deepEqual(operations(events).map(op => [op.type, op.entries?.length]), [["queue.replace", 2]]);
});

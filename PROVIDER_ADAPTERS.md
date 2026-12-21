# Provider adapters: known behaviour, problems and plans

Attune controls music apps through their *private* internals (TIDAL's Redux store,
Spotify's PlayerAPI, YouTube Music's store and player; for Apple Music, the web player's
MusicKit JS, which is mostly documented), injected over the Chrome DevTools Protocol. These internals
are undocumented and full of timing quirks. This file collects everything learned
about them, what is still broken or unverified, and how to make adapters robust,
so the next adapter starts from what we know.

How things are marked:

- **Verified live**: observed in the real app.
- **Mock only**: covered by the mocked tests in `core/tests/*.test.mjs` but not
  confirmed in the real app.
- **Assumed**: inferred or taken from public API formats, not yet confirmed.

Architecture and the bridge contract are in [BRIDGE_ARCHITECTURE.md](BRIDGE_ARCHITECTURE.md).

---

## 1. Shared lessons (all Chromium-based providers)

| Topic | What happens | Status | Where it's handled |
|---|---|---|---|
| Worker auto-attach | chromiumoxide auto-attaches to the page's workers with "wait for debugger on start". After our reload, TIDAL's renderer froze for about 2 minutes, so the bridge never became ready. A raw CDP reload was ready in 0.3 s. | Verified live, fixed | `install_bridge` turns auto-attach off on the page |
| Reload ignored | TIDAL 2.48 ignored CDP's `Page.reload` completely after a while (no navigation within 90 s, no dialog, neither `beforeunload` handler cancels), so the bridge never got injected and attaching timed out twice. `location.reload()` from the page reloaded it at once | Verified live, fixed | `install_bridge` reloads from the page if no navigation has started 2 s after `Page.reload` (ready 0.4 s later) |
| Hung reload fallback | If the bridge still isn't ready after 10 s, drop the CDP connection (which lets the page finish) and attach again once | Verified live (before the fix above) | `BridgeController::initialise` |
| Attaching reloads the page | The adapter must run before the app's own scripts (store discovery), so attaching reloads the app. Playback is interrupted once. | Verified live | Runtime settles before using state |
| After the reload | TIDAL first reports an empty queue, then restores its queue, then resumes playback by itself. All three look like local changes. | Verified live | `settled_state` waits until queue, current song and play state are stable |
| Entry IDs | Entry-ID mapping lives in the page, so a bridge reload mid-session gives new IDs | Verified live | Resync from a snapshot after re-injection |
| Echoes | Applying a remote change makes the app emit store changes that look like local edits | Verified live | 300 ms adapter suppression window plus runtime echo check (`state::is_noop` after translation). 1.2 s was too long: it swallowed real song-end advances. |
| Restarting the app | Killing a client that is merely mid-reload (port open, page missing) closed the user's app for nothing | Verified live, fixed | Only restart when the debug port is closed; the UI asks first |
| Child process stdio | A launched client inheriting our stdio kept our pipes open after exit | Verified live, fixed | Launch with null stdio |
| Browser started inside cargo's job | Started by an Attune that `cargo run` / `tauri dev` launched, the browser played **no media at all** (even a WAV made in the page stayed at "loading"); Apple Music hung at "loading". From a shell, with cargo's exact environment, it played, so it is cargo's job object, inherited by children. That job doesn't allow `CREATE_BREAKAWAY_FROM_JOB` | Verified live (Apple Music), fixed | `spawn_outside_job`: break away from the job, else let Explorer start the browser (`Shell.Application.ShellExecute`), else start it normally |
| Microsoft Store installs | Packaged apps live under `WindowsApps` and are launched through aliases. Passing the debug port is untested. | Assumed | Detected and reported as unsupported |
| chromiumoxide noise | Logs warnings for CDP messages it can't parse from newer Chromium | Verified live | Log filter `chromiumoxide::handler=error` |
| Playback needs a gesture | A browser refuses to start playback from a script until the page had a user gesture. Desktop apps allow it. | Verified live (YouTube Music) | Calls are evaluated as user gestures; the browser is launched with `--autoplay-policy=no-user-gesture-required` |
| Leave dialog | A page that is playing can block its reload with a "Leave site?" dialog | Verified live (YouTube Music) | `install_bridge` confirms `beforeunload` dialogs |
| Falling behind while buffering | On a slow connection a player buffers while the session plays on. Adapters never take a position read while loading for a seek (that threw everyone back, see YouTube Music), so the client stayed seconds behind and still showed "In sync" | Tested with a fake provider; not yet verified live. TIDAL extrapolates its position from the last play, pause or seek, so a stall may not show in what it reports | The runtime compares positions every second while synced (`check_drift`). Off by more than 2 s for 3 readings shows "N s behind" here and "Catching up" to the others; once the player plays on, one seek to the session's position (at most every 5 s, 3 times per song). Nothing is published |
| Pauses adding up to a gap | `playback.setPlaying` has no position: the server takes it as of when it accepts the pause, while each app stops wherever its player is | Verified live 2026-11-18 (TIDAL, Spotify, YouTube Music): each pause and play left TIDAL 0.1–0.3 s further behind and Spotify further ahead, 2.3 s apart after four cycles, each under the 2 s drift tolerance | After a pause the runtime moves every app (the one that paused too) to the session's paused position when it is more than 250 ms off (`align_paused_position`); a seek while paused can't be heard. Live after: 0–250 ms on every pause, no growth |
| A song only a quiet listener has | While others wait out a song they can't play, only those who can play it move the session on at its end. If they all stop following (an error in their app), everyone else waited forever: 8 minutes until someone removed the song, with a Spotify host on a free account | Seen live 2026-12-09 (Spotify host, TIDAL listener); fixed in the runtime, tested with a fake provider | A waiting client that has seen the session's song over for 5 s moves the session on itself (`end_overdue_song`), or restarts it with repeat one. The server takes a song end from anyone, even when only the host may change things. The session's position stops at a song's length, so the 5 s count from when this client first saw it over |
| Interruptions | Advertisements take over playback for a while | Verified live (YouTube Music); Spotify from its code and with a simulated ad, no real one yet | Adapter sends `Interruption`; the runtime steps out and rejoins after |
| Background timers | While the app's window is hidden and nothing plays, Chromium runs the page's timers once a second (a 25 ms timeout took 1000 ms). Polling loops slow down exactly while a track loads paused. | Verified live (TIDAL; Spotify, **also while playing**, as its sound is native; YouTube Music, where sound from the page lifts it, and selecting a song always starts sound). Hidden for more than 5 minutes, chained timers run **once a minute** (verified live, YouTube Music) | Waits react to the app's own signals, with a 250 ms fallback check: TIDAL store changes (`waitFor`, `holdUntil`); Spotify `update`/`queue_update` events (`watchPlayer`); YouTube Music store changes and `<video>` media events, caught in the capture phase (`watchPage`). Timers remain only for timeouts and stable periods, and the 150–180 ms debounce of local changes |
| Resuming a new list part-way | A new current song starts at 0 in the session (`queue.replace`), but **Spotify resumes an album or playlist where it was left** (seen 48 s, 164 s and 176 s in). The others then played that far behind, and the next resync (a stale queue edit, a rejoin) threw Spotify back to the session's position: heard as the song restarting, again on every resync | Verified live (Spotify + YouTube Music session), fixed | After a local replace that changes the current song, the runtime compares the provider's position with the session's and attaches where the provider really is to the replace (protocol 2 `playback`, `with_actual_playback`). Covers any provider. Live: Spotify resumed at 1:33, YouTube Music started at 1:34.5, within 20 ms of it |
| Joining an empty session | A provider that joins a session with an empty queue keeps its own queue. Its later changes (inserts, a play) refer to songs the session doesn't have: the server refused each, each refusal resynced to the empty session, and that **pauses**. Spotify starting a playlist was paused five times in a row and nothing was shared | Verified live (YouTube Music hosting after a reload, Spotify joining), fixed | While the session queue is empty, a local change publishes the provider's whole queue instead (`for_empty_session`), then its position and play state; inserts of entries the session already has are dropped |
| Long new queues | Every adapter used to look up all songs of a new queue before starting the current one. Songs from another provider carry no ISRC, so each is a text search: four at a time (Spotify, YouTube Music) or **one at a time** (TIDAL) | Verified live, fixed | All three start the current song first and look up the rest meanwhile (the lookups don't touch the queue, so they run alongside the start and its hold), then add the rest. Live: YouTube Music in sync after 1.5 s (81 songs, the rest 15 s later), Spotify playing after 0.9 s (49 songs, the rest 5 s later), TIDAL playing after 2 s; TIDAL's whole 51-song rejoin now takes 6.8 s (was about 23 s), see TIDAL search |
| Changes waiting behind lookups | A provider applies session changes one at a time, so while it looked up a long new list (6–15 s for 80 songs) a pause or seek from someone else reached it only afterwards | Verified live, fixed | The runtime loads the current song and the next 8 songs the provider doesn't have, and has the provider look the rest up in the background (`prefetch`, outside the adapter's queue of remote changes). Meanwhile those entries count as missing for index translation, like unavailable ones, but aren't reported. When the lookup is done they are added with a replace keeping the current song; a skip to one of them loads everything around it. Live: a pause on Spotify reached YouTube Music 0.9 s later while 72 songs were still being looked up; they were added about 7 s later without a restart (`defer_long_tail`, `on_prefetched`) |
| Remaster tags and band credits | Spotify names many classics "Title - 2016 Remaster", "Title - Remastered 2021" or "Title - 2015 - Remaster"; YouTube Music calls them "Title" or "Title (Remaster)". And YouTube Music credits "Purple Rain" to "Prince & The Revolution", Spotify to "Prince". YouTube Music didn't match 16 of 81 songs in a rock playlist | Verified live, fixed | All three adapters compare (and search) titles without remaster tags, like "(feat. …)" (`stripSameRecordingTags`); live, single and other versions keep their tags. An artist name that starts with the other one as whole words counts as the same act (4 characters or more). Live: 81 of 81. Looser case: "(Single Version; 2018 Remaster)" loses the whole bracket |
| Following a replace, then its seek | A follower applies session changes one at a time. When a provider shares a new list resumed part-way, the seek that follows the replace waits until the follower has looked up the whole list: YouTube Music played the 50-song list from 0 for 8 s, then jumped to Spotify's 1:35 | Verified live, fixed | Protocol 2: `queue.replace` carries the new current song's `playback` (position, play state), so no seek follows it |
| Same service, same song | Two YouTube Music users in one session found only about every other song of each other's queue (see 4, Search), although both had the very songs. Every client looked each song up again from its title and artists | Fixed 2026-11-15; lookups verified live, the ID path in tests | Each shared track carries the queuer's own ID (`provider` + `providerTrackId` in the track descriptor: TIDAL track ID, Spotify track URI, YouTube video ID, Apple Music catalog ID; never an Apple library `i.…` ID or a Spotify local file). A client on the same service plays exactly that, without a search (`matcher.knownId`). What each client then finds for other services travels too (`tracks.found`, see 7). Optional fields: an older server drops them, older clients ignore them |
| Comparing after a remote change | The app's state keeps changing for about a second after an action, which can push a debounce past a fixed suppression window; the delayed comparison then sees our own change as the user's. **With throttled timers it always happens:** the debounce takes a second, so it always fires after the 300 ms window | Verified live (TIDAL, Spotify, YouTube Music) | Every adapter resets the comparison base to the state the remote change produced: TIDAL `rebaseLocalChanges`, Spotify and YouTube Music `rebase()` at the end of `asRemoteChange`. Removing it makes both new tests publish an echo. **The rebase is only as good as the wait before it:** Spotify's queue write used to count as done while the old items still showed, and an echo followed (verified live, fixed) |

## 2. TIDAL

Reworked and tested live against TIDAL 2.48.0 (Electron 43.8.3, Chrome 150), by
attaching over CDP, reading its bundles (the `playQueue` and `playbackControls`
reducers, the player sagas, the player SDK) and recording store and media-element
traces. The account had no active subscription, so only 30-second previews played.
The adapter was injected into the running app and driven directly, not through
`SessionRuntime` (the `live_session` example) or a two-person jam.

### Verified behaviour

**Store and actions**
- Store discovery scans loaded modules for the `No global store set` accessor.
- Action types are written as template literals in the bundle, e.g. `` A(`playQueue/…`) ``.
- Sagas dispatch through the middleware, not through `store.dispatch`: wrapping
  `store.dispatch` only sees the UI's and our own actions.
- `playQueue.currentIndex` marks the current element; elements before it are history.
- **Queue types** (`playQueue.type`, from the reducer): `"local"` (normal), `"cloud"`
  (TIDAL Connect, Chromecast or Sonos: the queue lives on that device and most queue
  actions are ignored), `"cloudV2"` (a queue kept on TIDAL's servers, behind the
  server flag `cloud-queue-v2`, which was off). The adapter refuses to rewrite the
  queue while it is `"cloud"`. `"cloudV2"` is untested.
- An element is `{ context, mediaItemId, priority, uid }`. `priority` is
  `priority_none`, `priority_keep` ("play next" items, which TIDAL keeps together
  when skipping ahead) or `priority_history`. TIDAL's uids are `pq__<hex>__<n>`; it
  parses that prefix only in its cloud-queue code. **Any uid works** in a local queue.

**Writing the queue** (all verified live)
- `playQueue/RESET { currentIndex, elements }` sets the elements as given, uids
  included. The player saga then loads the current element **without playing it**
  (the SDK's `load(…, prefetch = true)`): a paused join is never heard.
- RESET doesn't keep a song that is already playing. TIDAL's "the player already
  has it" check reads `localStorage.playerState`, which it only writes when the
  window is hidden or shown, so in most tries it reloaded the song paused from 0.
- **Keeping the current song:** `playQueue/CLEAR_UPCOMING` keeps only the current
  element, `playQueue/APPEND_ELEMENTS { elements }` adds ours. Neither reaches the
  player; the song played on without a gap.
- `playQueue/CLEAR_QUEUE` empties the queue and **unloads the current track**: media
  product `null`, `IDLE`, sound gone within 0.3 s. It also resets shuffle and repeat.
- `playQueue/ADD_MEDIA_ITEMS_TO_QUEUE` with `overwritePlayQueue` (the old way)
  restarts the current song and starts a new one playing. No longer used.
- In-place edits still used for single changes: `ADD_AT_INDEX {context, index,
  mediaItemIds}` (`index` absolute, history included; gives a `priority_keep`
  element with TIDAL's uid), `REMOVE_ELEMENT {uid}` (not the current element),
  `MOVE_TRACK {fromIndex, toIndex}` (inserts then removes, so forward moves need
  `target + 1`; the element gets a new uid when it becomes `priority_keep`).
- The player needs TIDAL's metadata for every element (`content.mediaItems`).
  `content/LOAD_SINGLE_MEDIA_ITEM { id, itemType: "track" }` fetches one: three in
  parallel took 150 ms.

**Loading a track at a position**
- After RESET, `playbackControls.prefilled` is true until the player has the track
  (MEDIA_PRODUCT_TRANSITION, 40–200 ms). A SEEK before that goes to the previous
  track and is lost; a PLAY waits for the load.
- The track loaded paused keeps the previous track's `desiredPlaybackState:
  PLAYING`, so the store looks like it is playing.
- **Seek, then PLAY right away** is reliable: PLAY on a track loaded paused
  ("prefetched") makes the SDK reload it from the position the seek has just set
  (170 ms). A playing join or an advance starts at the right place 0.3–0.4 s after
  the request.
- **Paused at a position is not reliable in one step:**
  - A seek right after the load was undone about 230 ms later, when the player
    finished loading.
  - The player's own position (`activePlayer.getPosition()`) and the store's
    disagreed after that, in both directions (player 0 and store 12 s, and the other
    way round).
  - PLAY then sometimes reloaded the track twice, the second time from 0 (seen with
    every song loaded right after another one had played).
  - **Handled by:** the hold checks both positions; on a session PLAY the adapter
    seeks to the store's position first and holds again. All four test variants then
    resumed at 12 s. In the double-reload case the song may be heard from 0 for a
    moment before the seek.
- Resuming after 40 s paused reloads the stream (180 ms) and keeps the position.
- **Auto-resume after a reload** (`Ybt` in the bundle): at start-up TIDAL loads the
  `playerState` track at its saved position and plays it only if it was playing and
  the state is less than 15 s old.

**Search and lookups**
- **Text search through the open API** (verified live, 2026-11-12): `getSearchResults`
  of the open-API client, `GET /v2/searchResults?filter[query]=…&include=tracks,
  tracks.artists,tracks.albums&explicitFilter=INCLUDE`, answers with TIDAL's ranking
  (the `tracks` relationship, 20 per page) and every track's title, ISRC, length,
  availability, artists and albums in one response, about 400 ms. **They run in
  parallel:** 20 at once took 670 ms, and the right song ranked first for 19 of 20 (the
  20th isn't on TIDAL). The adapter uses it, six at a time, and falls back to
  `search/SEARCH_FOR` without it. `/searchResults/{id}/relationships/tracks` wants the
  opaque ID `/searchResults` returns, not the query (400 `INVALID_RESOURCE_ID`).
- **TIDAL's own UI doesn't use that endpoint**; its search page goes through
  `search/SEARCH_FOR`.
- **Metadata for the player** (`content/LOAD_SINGLE_MEDIA_ITEM`, `GET /v1/tracks/<id>`)
  runs in parallel too: 20 in 267 ms. Not a bottleneck.
- **How TIDAL plays a playlist** (from the sagas): `playQueue/ADD_TRACK_LIST_TO_PLAY_QUEUE`
  `{ trackListName: "playlists/<id>", context, position: "now" }` uses the list's loaded
  items if it has them (`ADD_ALREADY_LOADED_ITEMS_TO_QUEUE`), otherwise
  `FETCH_FIRST_PAGE_AND_ADD_TO_QUEUE` loads one page (`content/LOAD_LIST_ITEMS_PAGE`)
  and starts it, and `FETCH_REST_OF_THE_TRACKS_AND_ADD_TO_QUEUE` pages through the
  rest in the background and appends it. That is the order the adapters now use. It
  works on TIDAL IDs only, so it would help only with per-provider IDs (5.1).
- **A hidden TIDAL's hold is the slow part now:** in a 51-song rejoin the lookups
  waited 6.4 s for the current song's start and hold (timers run once a second while
  hidden) before they ran alongside it. The rejoin took 6.8 s.
- Only the latest `search/SEARCH_FOR` survives: a new search cancels one still in flight. Searches must run one at a time.
- Results are at `content.trackLists["search/tracks/" + encodeURIComponent(query)].sorted.defaultSort.items`.
- An empty result is `items: []` with `loading: false`. Anything else that's empty is still loading.
- **TIDAL lists the same recording more than once** (single and album: same ISRC,
  title, artists and length). The old adapter rejected the tie as "ambiguous", which
  is why "Shoong!" was never found. Now TIDAL's best-ranked one is taken.
- **ISRC lookup:** TIDAL's open-API client (an RTK Query API object with
  `reducerPath: "tidalOpenPlatformApi"`, found among the module exports) has
  `getTracks` with `filter[isrc]` and `filter[id]`. At most **20 values** per request
  (more is a 400 `INVALID_ARRAY_LENGTH`). 20 ISRCs took 360 ms; results come in any
  order, with title, ISO 8601 duration (`PT3M41S`), `availability` (`STREAM`) and,
  with `include: ["artists", "albums"]`, names. Lookups may run in parallel.
- The ISRC can match several releases (e.g. two of "Blinding Lights"). Album and
  length decide, otherwise any of them is the same recording.

**Play state**
- A pause is `playbackState: "NOT_PLAYING"` (`"PAUSED"` hasn't been seen).
- `playbackState` leaves `"PLAYING"` while a track loads.
- From the reducer: only PAUSE, STOP and SET_DESIRED_PAUSE_STATE set
  `desiredPlaybackState` to `NOT_PLAYING`; SET_PLAYBACK_STATE with `PLAYING` or
  `STALLED` sets it back to `PLAYING`. After a PAUSE the player confirms with
  `playbackState` up to a second later. So a requested pause counts at once (see
  `isPlaying()`).
- After switching tracks, the **previous track's `PLAYING` lingers** for a moment, so "same track and PLAYING" doesn't mean the new track has started.

**Position**
- `latestCurrentTime` is in seconds and valid *at* `latestCurrentTimeSyncTimestamp` (epoch ms).
- It is updated only on play, pause, seek and track changes, so reading it later needs extrapolation.
- After a seek TIDAL writes the new position once the player has sought, up to a
  second later.
- `playbackControls/TIME_UPDATE <seconds>` only sets the store's position (nothing
  in the player reacts to it).
- When a track actually starts, TIDAL resets the position to 0 (sometimes about 3 s after the request). This is not a seek: the adapter ignores it for 10 s after a track change.
- **Skipping keeps the old song's sync point for a moment.** Pressing next writes the sync point at the click (75.6 s into the old song), then shows the new track about 740 ms later still carrying it, and resets to 0 only about 220 ms after that (2026-11-13, recorded by polling `getState()` every 100 ms). The 180 ms debounce fell inside that window, so the skip was published as an advance to 75 s into the new song: Attune's progress bar carried on from where the old song was skipped (stuck at the end when that was past the new song's length), and the others were sent there. A song's natural end didn't show it (position 0, synced 0.1 s before). Fixed: a sync point from before the active track was seen to start is read as 0 at its start (`playbackOf`; a track already playing when the adapter attached is left alone). Test: "Skipping in TIDAL advances to the new song's start …". **Clicking another song** shows the same thing with a twist (recorded at 50 ms): the clicked song appears with position 0 but the previous song's start time (73.5 s before), so for about 150 ms it reads 101.9 s in, before TIDAL writes its own start time. The same rule covers it, since it looks at when the position was taken, not its value. Test: "Clicking another song in TIDAL …".
- **A track TIDAL still has loaded shows at the click itself.** After a repeat-one restart (TIDAL had moved on to the next song, the session loaded the ended one back), skipping to that next song again switched within about 5 ms of the click, still carrying the old song's sync point (21.8 s), so the guard above (a sync point *older* than the track's start) let it through: the skip was published as an advance to 21.8 s into the new song, and Attune then sought TIDAL there to "catch up" (2026-11-15, from a user's log). Fixed: a sync point taken within 1 s of the track's start that is further in than the track has been playing (plus 1.5 s) is read as 0 too. Test: "Skipping to a track TIDAL still has loaded …".

**Timers while TIDAL is in the background**
- While TIDAL's window is hidden and nothing plays, Chromium runs the page's timers
  **once a second** (a 25 ms timeout took 1000 ms); with sound playing they run
  normally. Polling waits therefore took up to a second per step exactly while a
  track loaded paused. Store notifications aren't delayed (they come from media and
  network events), so the adapter waits on store changes instead of polling.

**Other details**
- **Shuffle, repeat and autoplay** (verified live; found by reading the bundle):
  - **Where the state lives:** `playQueue.shuffleModeEnabled`, `playQueue.repeatMode` (`REPEAT_OFF 0`, `REPEAT_ON 1`, `REPEAT_ONE 2`), and `settings.autoPlay` ("keep playing similar content when your queue ends").
  - **Repeat and autoplay actions:** `playQueue/SET_REPEAT_MODE` with the mode number, and `settings/SET_AUTOPLAY` with a boolean.
  - **Shuffle actions:** `playQueue/ENABLE_SHUFFLE_MODE` and `playQueue/DISABLE_SHUFFLE_MODE` only flip the flag, with no payload. TIDAL's own buttons use `…_AND_SHUFFLE_ITEMS` / `…_AND_UNSHUFFLE_ITEMS`, which reorder the queue.
  - **Persistence:** all of them are saved by TIDAL (`LOAD_PLAYER_SETTINGS_FROM_LOCAL_STORAGE_SUCCESS`).
- End of the queue (from the saga): with autoplay on, TIDAL starts a radio of the last
  track; otherwise it pauses.
- **Track radio, as autoplay plays it** (read in the saga `playbackEnded`, run in the app
  2026-12-05): `tracks/{id}/mix` (v1) or the open API's
  `tracks/{id}/relationships/radio` (`getTracksByIdRelationshipsRadio`, 255 ms) names the
  song's `TRACK_MIX`; autoplay dispatches `mix/PLAY_MIX` with `fromIndex: 1`. Its songs come
  with `mix/LOAD_TRACK_LIST_FOR_MIX_ID { mixId }` into `content.trackLists["mixes/<id>"]` and
  `content.mediaItems` (99 songs, 510 ms), **the first being the song itself**. Loading the
  list changes neither the queue nor playback. The adapter's `recommend` uses this (see
  "Autoplay" in BRIDGE_ARCHITECTURE.md).
- Covers: `mediaItem.album.cover` is a UUID; the image is `https://resources.tidal.com/images/<uuid with / for ->/320x320.jpg`. Assumed from the API format, and it showed correctly in the app.
- An inactive subscription plays only 30-second previews, which limits testing positions past 30 s.

- **Loading a song takes TIDAL up to 4 s** (traced 2026-12-20): `prefilled` stays true until it
  has the song, and PLAY sometimes loads it a second time. The hold gave up after 5 s and left
  the song behind until the drift check caught up; it now waits 10 s. A seek made meanwhile can
  land over a second late, where it aimed; that was published as the user's and sent everyone
  back.
- **Nothing is reported while a remote change is applied** (from logs, 2026-12-10). Only a
  300 ms window kept the half-loaded queue private: lookups took longer, and the one song
  loaded so far replaced the session's 81. A song the user starts during the lookups is
  compared and shared once they are done.
- **TIDAL can end up with a list of its own** (from logs, 2026-12-10): after a start that failed
  with "No active player" it had none of the session's songs, and the adapter said all was
  well. It now loads the session once more, then reports an error; the runtime also reloads the
  session when an app stays on another song for 5 s.

- **A queue Attune loaded was lost at the next page load** (found 2026-12-20, TIDAL 2.49):
  TIDAL saves its queue in IndexedDB (`_TIDAL_<user>playQueue`), the songs' metadata
  (`mediaItems`) only after actions that add songs, `CLEAR_UPCOMING` or `REMOVE_AT_INDEX`.
  `RESET` and `APPEND_ELEMENTS` save nothing, and a skip saves the elements alone. At start-up
  TIDAL drops the whole queue if one song has no metadata: no song, no playback bar. Its native
  player wasn't told, so a song that was playing went on to its end. `saveQueue` now follows
  every load with `ADD_NOW_REST_OF_TRACK_LIST` without songs, which changes nothing and saves
  everything. Verified live: 59 songs, a skip and a reload, and the queue and bar were back.

### How the adapter handles it now

- **Replacing the queue:** keeps the current song with CLEAR_UPCOMING +
  APPEND_ELEMENTS when it stays, otherwise RESET with only the current song (loads
  paused), then `startLoadedTrack` holds position and play state. The rest is looked
  up after that and added with CLEAR_UPCOMING + APPEND_ELEMENTS (`appendUpcoming`),
  if the song is still current. Joining an 81-song Spotify queue (no ISRCs) played
  after 2 s; the lookups took another 36 s. An empty session queue is CLEAR_QUEUE.
- **No loud resume after attaching:** connecting while a song played blasted it
  for a split second, then the pause from `settle` put it back to the user's
  volume. TIDAL saves `_TIDAL_<user>playerState` (`currentlyPlaying`, position,
  time) as the page unloads, and after `BOOTSTRAP_DONE` resumes if it was playing
  less than 15 s ago. Its native player is created with `setVolume(100)` and only
  gets the user's volume (`desiredVolumeLevel` × normalisation) once the stream's
  info is in, so the resume starts at full volume. Read from TIDAL 2.48's bundles
  (`nativePlayer-*.js`, the restore saga in `index-*.js`); the user's volume was 2
  of 100. The init script runs before TIDAL's scripts and marks the saved state
  paused (`keepRestorePaused`), so TIDAL restores the song where it was, paused.
  `settle` still pauses if anything plays. Not yet heard live with the fix.
- **Entry IDs live in the uids** (`pq__attune__<entryId>`). TIDAL saves its queue
  with them, so they survive a bridge reload.
- **Another TIDAL listener's ID is checked before it is used** (from a log,
  2026-11-16): a remote insert put a shared TIDAL ID straight into the queue
  (`ADD_AT_INDEX`) without `LOAD_SINGLE_MEDIA_ITEM`. This TIDAL never had metadata
  for it (162468397, likely not in this account's country), so every `getState`
  threw "metadata unavailable" and the next remote advance failed: out of sync until
  rejoining. Now a shared ID is used only if its media item loads, otherwise the
  song is matched here like any other; inserts load metadata as replaces already
  did; and a queued element TIDAL has no metadata for is described with the
  session's descriptor instead of failing the whole state.
- **Lookups:** ISRCs in batches of 20 first (cached per ISRC), then the open API's
  text search six at a time (the title without "(feat. …)" and the main artist, then
  the full title and all artists), or the app's search one at a time without it.
  Titles are compared without "(feat. …)".
- **No echoes, measured live:** after every remote change the comparison base for
  local changes is reset to the state that change produced (the store kept changing
  for about a second, which pushed the debounce past the 300 ms window). A position
  jump to where our last seek should land is ours. In a scripted run (join, replace
  keeping the song, advance, pause, seek, empty) nothing was published; the user's
  pause, seek, play, skip and removal in TIDAL were.
- **The user's queue edits are small operations** (2026-11-18): an insert, removal or
  move in TIDAL is published as `queue.insert`/`remove`/`move`, as the other adapters
  do. Before, every edit was a `queue.replace` of the whole queue (one removal sent 78
  songs), which the server refuses as stale if someone else edited meanwhile.
- **A start that times out is caught by the runtime** (2026-11-18, live, TIDAL hidden):
  for a remote Next TIDAL loaded the song paused and `startLoadedTrack` gave up after
  5 s without an error; TIDAL stayed silent, shown in sync, until the next song. Now
  the runtime starts an app that sits paused on the session's song for 3 s while the
  session plays (`restart_if_stopped`).
- **Right after a pause the store's position can be far off** (2026-11-18: 21 s, an old
  sync point). The runtime's move to the session's paused position puts it right.
- **Timings measured** (TIDAL hidden): join playing 0.9 s, paused join 1.0–2.6 s,
  replace keeping the song 0.5–0.7 s (no gap), advance 0.9 s (sound after 0.34 s),
  seek 15 ms, empty queue 25 ms, resume after a paused join 0.7–1.2 s.

### Open problems

1. **Per-provider IDs.** The session still carries only title, artists, ISRC, album
   and duration. With an ISRC, TIDAL now finds the exact recording; without one (e.g.
   from Spotify, which has none) it falls back to text search. Per-provider IDs (5.1)
   would remove the lookup for same-provider groups.
2. **Big queues without ISRCs** are searched six at a time through the open API (a
   51-song rejoin took 6.8 s, most of it the current song's hold while hidden). Without
   the open API (an older or newer TIDAL) it falls back to one at a time.
2a. **A remote Next while hidden is slow** (2026-11-18): an advance is a replace (RESET
   with the new song, then the rest appended), and the hold takes up to 6 s with the
   window hidden. Meanwhile TIDAL's queue has 1 song; once it played 2.6 s behind until
   the drift check caught it up. Skipping to the next element in place would avoid the
   reload.
3. **A paused join can be heard from 0 for a moment** when the session resumes, in
   the double-reload case above. Why the player sometimes loads twice isn't known.
4. **Some edits still replace the whole queue:** inserting at the front, removing or
   moving the current song, and anything while the queue isn't a direct view of
   TIDAL's (a track played outside the queue). With RESET these no longer start the
   song playing, but a new current song is reloaded.
5. **Local-change suppression is still partly time-based** (300 ms after a remote
   change, and while holding a loaded track). A real user action inside that window
   is lost.
6. **Autoplay, shuffle and repeat during a jam.** Shuffle and repeat are turned off for the length of a jam (see 5.9). Autoplay is left alone: changes of `settings.autoPlay` are reported as `Autoplay`, and when TIDAL plays the last song's radio (`mix/PLAY_MIX` replaces the queue) the adapter pauses it and sends `OwnAutoplay` (mocked; recognised by the session's last song having nearly ended, autoplay on, and a song the session doesn't have now current). A repeat press is reported as `playback.setRepeat` (the runtime toggles the session's repeat) and TIDAL's own repeat is set back to `REPEAT_OFF`. TIDAL's shuffle button (`…_AND_SHUFFLE_ITEMS`) reorders the queue in the same action, so the new order is shared like any queue edit; then only the flag is cleared (`DISABLE_SHUFFLE_MODE`, keeps the order). Verified live (2026-11-14): the footer's shuffle button reordered the queue, the new order reached three other clients, and `aria-checked` was back to `false`.
7. **Casting and the cloud queue:** writes are refused while casting; `cloudV2`
   (server queue) is untested and RESET is not synced to the server there.
8. **Not done yet:** the `live_session` example and a two-person jam with the reworked
   adapter, and a test with a full subscription (positions past 30 s, the native
   player used for lossless).

## 3. Spotify

Reworked and tested live against Spotify 1.3.8.620 (Chrome 151), by attaching over CDP,
reading its code and recording its events. Not yet run through `SessionRuntime`
(the `live_session` example) or in a two-person jam.

### Verified behaviour

**Services and where things live**
- The platform object (service registry) is a prop on React fibers: `props.platform.getRegistry()._map`, keyed by symbols (`PlayerAPI`, `SettingsAPI`, `GraphQLLoader`, …).
  - Some components get `props.playerAPI` directly. Taking the first of either found the PlayerAPI without the platform, so search and settings were missing. The adapter prefers the platform.
  - `SettingsAPI` and `GraphQLLoader` are created lazily: they don't exist yet when the adapter becomes ready (0.3 s after the reload). They are looked up when used.
- `PlayerAPI` is a wrapper around the native player, which it reaches through `_contextPlayer` (protobuf RPCs: `play`, `setQueue`, `stop`, `seekTo`, …). RPCs answer `{ error, reasons }` instead of throwing.
- `PlayerAPI.getEvents()` emits `update` (the new state), `queue_update`, `action` / `command` (a PlayerAPI call is about to run) and `queue_action`.
- The state changes **only** with an `update` event, some 10–300 ms after a call resolves. `queue_update` can follow up to 500 ms after its `update`.
- One change produces a burst of updates (2–6 within 100 ms).

**The queue**
- Upcoming items have a `provider`: `"queue"` (added by the user), `"context"` (rest of the playlist or album), `"autoplay"` (recommendations).
- The state's `nextItems` is cut off at **50** items (`getCapabilities().maxNextTracks`). The full list is `_queue.getInternalQueue().nextTracks` (60 queued items were all there). It carries only string metadata (`title`, `artist_name`, `artist_name:1`, `album_title`, `duration`).
- A playlist shows a window of its remaining tracks, not all of them.
- Every item has a `uid`. Queue uids start with `q`. A queued item keeps its uid when it becomes the current track.
- **uids are reused:** playing the same single track twice gives the same uid. A current track that didn't come from the queue is treated as a new occurrence.
- **The queue is written as a whole:** `_contextPlayer.setQueue({ nextTracks, prevTracks, queueRevision })`. PlayerAPI's own `addToQueue`, `removeFromQueue`, `reorderQueue`, `insertIntoQueue` and `clearQueue` all do this.
  - It never touches the current track.
  - Existing items are kept by passing them back unchanged. New ones need only `{ contextTrack: { uri, uid: "", metadata: { is_queued: "true" } }, provider: "queue" }` and get a uid.
  - An outdated `queueRevision` is refused with error code 3 (returned, not thrown). A write right after `play` meets this, as the play changes the queue. Revisions aren't counters: one went back to an earlier value during a write.
  - Playlist items can be removed, reordered and inserted between. A queue item placed behind playlist items becomes a `"context"` item and keeps its uid; marking a playlist item as queued gives it a new uid.
  - Autoplay items can't be edited: Spotify regenerates that list about a second later.
- Clicking a later item in Spotify's queue drops the queued items before it.
- **With repeat on, the upcoming list is what will play, not the queue** (from a listener's log,
  2026-12-10): repeat one lists the current song 50 times, repeat all the same songs over and
  over, always with the same uids. The adapter published that list; the server refused the
  repeated entries, and the resync undid a song started at the same moment. It now counts each
  uid once, switches repeat off first and compares afterwards.
- **A move of the new song to where it already was** (from logs, 2026-12-10): about a second
  after following someone's Next, the adapter sent `queue.move` of the current song to 0, and
  TIDAL restarted the song for it. The diff gives exactly that when a list has the current song
  twice and then once, so Spotify probably still lists it as next for a moment; a live trace of
  six Nexts (1.3.13) didn't show it. Each uid counts once now, and a move that changes nothing
  is a no-op for clients and the relay.
- **After a play, only three queued songs show at first** (verified live 2026-12-20, 1.3.13):
  with 18 queued, the state listed 3 as soon as the new song was current (17 ms after `play`
  answered), the internal queue followed some 30 ms later, and all were back about 290 ms
  after that, behind whatever had been written meanwhile. The adapter wrote in that gap,
  took the hidden songs for missing and queued them again, so every song was there twice,
  and the next edit failed with "Spotify did not show the new queue". It now waits for the
  queued songs to show in both lists before it writes (`waitForQueued`).

**Loading and play state**
- `PlayerAPI.play({ uri: track }, origin, { seekTo })` starts at the position, but **drops `initiallyPaused`**. `_contextPlayer.play` with `preparePlayRequest.options.initiallyPaused` and `seekTo` loads the track paused at the position (verified at 45 s). So no correcting afterwards is needed, unlike TIDAL.
- Playlists go through another service that ignores both options.
- A custom play origin (`featureIdentifier: "attune"`) is accepted.
- Playing a single track makes that track the whole context. Nothing follows it except queued items, and queued items survive the play.
- A track loads in about 200 ms: `isBuffering` true, then false. `isPaused` is false meanwhile.
- **A paused track often reports `isBuffering: true`** for as long as it is paused. Ignoring buffering states (as the old adapter did) loses pauses.
- `positionAsOfTimestamp` is the position at `timestamp` (epoch ms), like TIDAL's sync pair. No late reset to 0 after a track starts was seen.
- `pause()` while paused and `resume()` while playing throw (`not_paused`).
- `_contextPlayer.stop({})` unloads the current track and empties the queue. So an empty session queue can be applied (TIDAL can't).
- **End of the queue** (autoplay off): Spotify returns to the track its context started with, paused at 0. With a queue loaded by Attune that is the song the jam was on when this client joined. The adapter reports only a pause and keeps the finished entry current until the user does something.
- **Attaching:** a page reload doesn't interrupt playback (the player is native) and the state is there immediately. `settle` pauses anyway, as the contract says.

**Shuffle, repeat, autoplay**
- State: `shuffle`, `repeat` (0 off, 1 context, 2 track). Actions: `setShuffle(bool)`, `setRepeat(n)`.
- Autoplay: `SettingsAPI.autoPlay.getValue()` / `setValue(bool)`. After switching it off, the recommendations leave the queue within about a second. Attune only reads it.
- **Its songs at the end of the queue** (verified live 2026-12-05, 1.3.8): with autoplay on,
  `nextItems` lists 50 `provider: "autoplay"` items behind the last song, and when it ends
  the next one becomes `state.item` with `provider: "autoplay"` (the context stays the old
  one). The adapter pauses such an item once and sends `OwnAutoplay`; injected live, it
  paused Spotify's pick 0.9 s after it started and reported no operation.
- Spotify refuses to change shuffle and repeat while it plays recommendations (`restrictions.disallowTogglingShuffleReasons: ["autoplay"]`).
- **Song radio for `recommend`** (verified live 2026-12-05, 1.3.8): autoplay itself runs in
  the native player. The `Transport` service's `request(url, { method, responseType: "json" })`
  signs requests whose URL starts with `@webgate/` (expanded to the app's spclient host);
  the same URL with the host written out goes unsigned and gets 401.
  `@webgate/radio-apollo/v3/stations/<track URI>?count=10&autoplay=true` answers in 300 ms
  with songs (not the seed): URI, title, main artist, album and art, **no length and no other
  artists**. `@webgate/inspiredby-mix/v2/seed_to_playlist/<URI>` names the "song radio"
  playlist instead. The Web API (`@webapi/v1/tracks`), which has lengths and ISRCs, answered
  429 (rate-limited for the app). The session plays the list in order, so the adapter looks
  every song up with its search (same URI, four at a time) for its length; a song the search
  doesn't list keeps its place without one. Mocked; with six songs looked up, `recommend`
  took 1.9 s live.
- **Following the autoplay switch** (verified live 2026-12-05, 1.3.8):
  `SettingsAPI.autoPlay.subValue(callback)` calls back with each new value and returns a
  function that ends the subscription. There's no call on subscribing, and each one comes
  **0.2–1.3 s late**, so a callback can be for a value Attune has since replaced: the adapter
  only counts it as the user's press when `getValue()` still says the same.
- The main code is in a V8 snapshot (`xpui-snapshot.js` is 11 KB), so a bundle search only
  covers the lazily loaded chunks; live objects are the way in.
- Shuffle is remembered per playlist: playing a playlist turns its shuffle setting on.
- Repeat-context fills the upcoming list up to 50 by repeating the playlist.

**Search**
- GraphQL through `GraphQLLoader(operation, variables)`; operations are `{ name, operation: "query", sha256Hash }`. `searchTracks` takes `{ searchTerm, offset, limit, numberOfTopResults, … }` and returns title, artists, album, duration and playability.
- The hash is in `xpui-routes-search.js`. The adapter reads it from the loaded modules, else fetches that script, else uses the 1.3.8 hash. The old "type into the search box" warm-up is gone.
- **`isrc:<code>` works as a search term.**
- Searches are independent: four at once took as long as one (about 350 ms).
- The same recording appears several times (single, album, deluxe) with equal title, artist and duration. The adapter takes Spotify's first.
- Titles differ between services: "Shoong!" is "Shoong! (feat. LISA of BLACKPINK)" here. Featured-artist suffixes are ignored when comparing.

**Waiting and echoes** (verified live against Spotify 1.3.9.2055, Chrome 156, with its
window hidden, by injecting the adapter into the running app and driving it directly;
afterwards the adapter was disposed and Spotify put back on the user's list, song,
position and pause)
- **Timers are throttled even while Spotify plays:** a 25 ms timeout took 680–990 ms,
  playing or paused. The sound comes from the native player, so the page counts as
  silent.
- **The waits react to Spotify's events now** (`watchPlayer`: `update`/`queue_update`,
  plus a 250 ms fallback check). Old adapter, hidden: play, seek, remove and pause about
  1.0 s each, a paused advance 2.0 s, a paused join 2.6 s. New: play 25 ms, seek 15 ms,
  remove 110 ms, pause 265 ms, advance 115–330 ms, a paused join 0.55–1.1 s, of which the
  searches are about 0.5–0.9 s.
- **A queue write right after `play` is refused** (code 3): the play changed the queue,
  and the queue shows the new revision with one of the next updates. The retry used to
  sleep 100 ms (330 ms while hidden). It now waits for the revision to change and
  retries at once.
- **When a queue write counts as done:** the state has to show the items we sent, not
  just the same songs. Rewriting songs that were already queued as new items (new
  entries for them) kept showing the old items, with the old uids, for another 120 ms.
  The revision changed several times per write, once **back to its earlier value**
  (revisions aren't counters), before the new items showed. The old check accepted the
  write at once, mapped the entries to the old uids, and about a second later published
  the new uids as the user's `queue.replace` (seen live 4 times in a row). Now: new items
  must have uids that didn't exist before, kept items their own uid, and queued items
  left out must be gone. After the fix, nothing was published in three such joins, a
  same-queue join (1 ms) or the sequence join, play, seek, remove, pause, advance.
- **Echoes, the TIDAL problem itself:** not affected, as `asRemoteChange` already rebased
  when an action finished. The wait above was the gap: the rebase captured a state
  Spotify hadn't finished producing.
- **Positive control:** a seek made through Spotify's own PlayerAPI was published after
  0.8–1.0 s. That is the 150 ms debounce while hidden.
- **Left to check live:** whether unshuffling re-orders the playlist later than the
  `shuffle` flag (publishing that would be correct, since the queue did change).

**Two-provider session** (verified live with YouTube Music through `SessionRuntime`, the
`live_pair` example, 2026-11-12): play, pause, seeks, skips, song ends and queue inserts
went both ways without echoes; YouTube Music trailed by 0.1–1.2 s.
- **Starting an album or playlist** publishes `queue.replace` and, about 0.2–0.5 s later,
  either a second `queue.replace` (same current song) or one `queue.insert` per song that
  Spotify adds once the context is loaded (nine for a 13-song album).
- **It resumes the context where it was left**, not at 0 (see the shared lessons).

**Advertisements** (from Spotify 1.3.8's code, 2026-12-09; the account has a
subscription, so no real one has been seen):
- The player state's `item` is then `{ type: "ad", uri: "spotify:ad:…" }`. Spotify's own
  now-playing view asks exactly `item?.type === "ad"` (module `53019`); the state builder
  sets it for `spotify:ad:` URIs, with `metadata.is_advertisement === "true"`.
- During one, Spotify refuses plays and skips with the reason `ad_disallow`
  (`PLAY_RESTRICTED` → "skip ads to hear song", `SKIP_TO_NEXT_RESTRICTED`).
- `AdManagers.inStreamApi.getInStreamAd()` is no help: it stays enabled = false on a
  subscribed account and isn't cleared when the advertisement ends.
- The adapter sends `Interruption { active, reason: "advertisement" }` when the item turns
  into an ad and back (checked first, also while a change is being applied). A session
  change during an ad does nothing and is told again (in case the runtime missed the
  start), and so does a change that Spotify refuses with `ad_disallow`. The runtime steps
  out and loads the whole session again afterwards. What Spotify plays after the ad is
  not published as the user's.
- **Simulated live:** the adapter ran beside Attune's in the live client with the
  PlayerAPI behind a proxy that returned an ad item. It reported the start once, showed
  nothing playing, skipped a seek without calling Spotify, reported the end, and
  published no operation.
- **Left to check with an account without a subscription:** whether an ad shows as one
  item or a run of them, whether `isPaused`/`timestamp` follow it, how Spotify's queue
  looks meanwhile, and what plays after it.

**Timings measured:** adapter ready 0.3 s after the reload; a 5-song snapshot 1.0–1.3 s; 72 songs (12 different ones) 2.0 s; a queue edit 130 ms; a skip 50 ms.

### Open problems

1. **No ISRC.** Spotify's player doesn't carry ISRCs, so tracks it puts into a session have none. Other providers then fall back to title and artist. A metadata lookup (a track GraphQL query or the metadata extension service) could fill it in.
2. **After the queue ended,** a remote insert or play makes Spotify load the finished song again from the start, while the session thinks it is at its end. Rare, and the next song change fixes it.
3. **Podcasts and local files** aren't tracks. While one plays, nothing is reported. Advertisements are handled as interruptions (see above), but haven't been seen live: the test account doesn't get ads.
4. **Changes from another device** (Spotify Connect) haven't been tested.
5. **Starting a jam from a playlist** publishes the window of upcoming playlist tracks Spotify shows (about 15–50). As it moves on and shows more, those are published as inserts. Not tested with a session server.
6. **The local-change suppression is still partly time-based:** 300 ms after a remote change, though the change itself is now waited for. A user action in that window is lost.
7. **Shuffle and repeat during a jam.** A repeat press is reported as `playback.setRepeat` and `setRepeat(0)` puts Spotify's back. For shuffle the adapter waits 600 ms (Spotify shows the shuffled order a moment after the flag), shares the order, then calls `setShuffle(false)`; Spotify then puts its old order back, so the shuffled order is written again with `writeUpcoming`. **Verified live (2026-11-14): Spotify's shuffle never reorders queued songs**, only a playlist or album it plays, and a session's songs are queued items. So when a press produced no queue change (none shared within ~600 ms of it), the adapter shuffles the upcoming songs itself, loads them through its own `queue.replace` and shares that replace; the button reads "Enable Shuffle" again. Repeat presses were reported and undone live. Autoplay is only followed, with `subValue` (see "Shuffle, repeat, autoplay").
8. **80-song queue limit** (verified live 2026-11-14): Spotify keeps at most 80 queued songs. A write of 91 showed 80 and timed out ("Spotify did not show the new queue"), putting the session in Error. The adapter now writes 80 and keeps the rest in `overflow`, reports them as part of its queue (so the runtime doesn't see songs missing), and refills from it once fewer than 60 are left. Live: a 92-song session loaded in step.
9a. **A playlist runs on past the session's queue** (verified live 2026-11-18): after
   Spotify's own "Add to queue" with a long playlist, Spotify showed 80 of it and one more
   each time a song ended or a queued one was removed. Moving on by itself, the adapter
   shared that song; moving on for another listener's song end (a remote advance), it went
   into the baseline unreported, and Spotify's queue grew past the session's by one per song
   (6 after a few). Now the adapter publishes what Spotify added after a remote advance
   (`noteRevealed`), and the runtime puts an insert past the session's end at its end (the
   server refused it as out of range, and the resync didn't remove the songs). Live: 81
   songs kept through three remote Nexts and two removals.
9b. **A hidden window doesn't repaint** (2026-11-18): its clock stood at 0:08 while the
   song played on, and the shuffle button read "Disable Shuffle" with shuffle off. Don't
   read Spotify's UI for its state; its player API is current.
9c. **Only `index.html` reloads** (2026-11-18): Spotify's own navigation keeps the page
   address at `xpui.app.spotify.com/index.html` (a link to an album changed the view, not
   the address). A test that moved the page with `history.pushState` left it on
   `/search/…`; the bridge's reload then couldn't load it, Spotify opened that address in
   the default browser, and the bridge never became ready.
9d. **Resumes run a little ahead** (2026-11-18): after a play Spotify was 0.3–0.9 s ahead of
   the session, most when it resumed itself. It resets at the next pause, under the drift
   tolerance.
9. **Intermittent** (seen once, 2026-11-14; maybe the short queue after a play, see "The queue"): applying a remote `queue.remove` hung for ~20 s and failed with "Spotify did not show the new queue"; a resync recovered it. Not reproduced in two more tries, including after a pause and resume in Spotify right before.
8. **Debug port:** Attune's config expects Spotify on 9223. `--remote-debugging-port=<port>` needs the `=`; with a space Spotify ignores it without a word.
9. **Store version:** still unchecked.
10. **Not done yet:** a song missing on the Spotify side. Sessions with YouTube Music and with TIDAL were run live (`live_pair`).

## 4. YouTube Music

Built and tested live against music.youtube.com (client `WEB_REMIX 1.20261110.04.00`) in
Microsoft Edge 157, on an account without a subscription (so with advertisements), by
attaching over CDP, reading the page's code and recording its store actions. The Rust
controller attached to it and applied changes (`live` example). Not yet run through
`SessionRuntime` (the `live_session` example) or in a two-person jam.

### One-time setup

YouTube Music has no desktop app. Attune opens it as an app window of an installed
Chromium browser (Edge, Chrome or Brave), in a browser profile kept only for this
(`%LOCALAPPDATA%\Attune\YouTubeMusicProfile`, or `ATTUNE_YOUTUBE_MUSIC_PROFILE`).

**Which browser:** the default one if it's Edge, Chrome or Brave, else the first of those
installed, in that order. Firefox can't be used: it has neither Chromium's debug port nor
`--app`. Each browser has a profile folder of its own (`…Profile` for Edge, `…Profile-Chrome`,
`…Profile-Brave`), so changing the default browser means signing in again.

**Signing in** happens in the window Attune opens, debug port and all; the profile remembers
it. In November 2026 Google refused sign-ins there (seen by the user), so the connect screen
had a separate "Sign in first" window without the port. On 2026-12-21 the user could sign in
in the debugged window, so that step was removed. Why it changed isn't known: if Google
refuses again, sign in once by running the command below without `--remote-debugging-port`,
then close that window. While such a window is open, a new launch joins it and gets no debug
port, and Attune reports that it couldn't connect.

Signing in is optional: the page also plays signed out. The launch command is

```
<browser> --user-data-dir=<profile> --remote-debugging-port=9224
          --autoplay-policy=no-user-gesture-required
          --no-first-run --no-default-browser-check --app=https://music.youtube.com
```

- Browsers ignore `--remote-debugging-port` on the user's default profile, hence the
  profile of its own.
- Attune never closes the browser to restart it: it holds the user's other windows.
- **The browser can outlive the music window** (background mode, another window of the
  profile), debug port included. Until 2026-12-21, Open then waited 30 s for a page that never
  came, and closing the window while connected went unnoticed. Now, if the page isn't back
  within 3 s, the same command runs again, which opens it in the running browser; and the
  connected window is watched by its CDP target ID, which stays the same when the window goes
  to another site, e.g. to sign in (verified live in Edge 159, for Apple Music).
- The profile holds the Google sign-in. Keep it out of version control (`/EdgeProfile/`
  is ignored in this repository for that reason).

### Verified behaviour

**Where things live**
- Script and file names are generated (`/s/player/fad7e4e9/…`, `/s/3d91f0af/…`) and the
  code is minified, so nothing depends on either. Everything is reached from two custom
  elements with fixed tag names and their named properties:
  - `ytmusic-player-bar`: `.inst.store` (Redux store), `.inst.queue` (queue service),
    `.inst.playerApi` (the YouTube player API).
  - `ytmusic-app`: `.inst.networkManager` (signed-in requests to YouTube's API).
  - Elements forward to a controller in `.inst`; the adapter falls back to the element.
- Some properties do have generated names (`JSC$13963_playerController`). They are not used.
- The player API is ready about 0.9 s after a reload.

**The queue**
- `store.getState().queue`: `items`, `selectedItemIndex`, `nextQueueItemId`,
  `automixItems` (the autoplay list), `autoplay`, `repeatMode` (`NONE`, `ALL`, `ONE`),
  `shuffleEnabled`.
- An item is `{ playlistPanelVideoRenderer }` (title, byline, length, video ID), or a
  `playlistPanelVideoWrapperRenderer` around one when a song also has a video version.
- Each item has a number of its own in `navigationEndpoint.watchEndpoint.index`, handed
  out from `nextQueueItemId`. **The numbers start again from 0 when the queue is cleared**,
  so they identify an item only until then.
- Items before the current one are kept as history.
- **`selectedItemIndex` is left behind when the queue is replaced** (seen: 1 item, index 6).
  The current item is the one with `selected: true`; the queue service's
  `getCurrentItemIndex()` knows.
- The player follows the store. The action names are plain strings in the reducer:
  - `UPDATE_ITEMS { currentIndex, items, shouldAssignIds, nextQueueItemId }` replaces
    everything after the current item and never touches playback.
  - `CLEAR`, `ADD_ITEMS { items, index, shouldAssignIds, nextQueueItemId }`,
    `MOVE_ITEM { fromIndex, toIndex }`, `REMOVE_ITEM index`, `SET_INDEX index`.
  - The queue service's `selectQueueItem(item)` makes an item current and starts it.
- Queue items for video IDs come from `music/get_queue { videoIds }` (100 ms for four),
  which is what the app itself uses for "add to queue".
- Edits are instant (0–4 ms) when the songs are already in the queue.
- **Server queues:** the signed-in app also keeps the queue on the server
  (`serverQueuesEnabled`). Store edits bypass that. No effect was seen within a session.

**Loading and play state**
- **Starting playback needs a user gesture.** Without one, the track loads and stays
  "unstarted" (player state -1). Attune launches the browser with
  `--autoplay-policy=no-user-gesture-required` and marks its calls as user gestures
  (`Runtime.evaluate` with `userGesture`), which also covers a window the user started.
- Selecting an item always starts it **from 0, playing**; a paused start wasn't found.
  The adapter re-applies position and play state until they hold (like TIDAL). A paused
  join landed at 30.000 s.
- A track starts in 0.5–0.9 s. Meanwhile the player still reports the previous video.
- Player states: -1 unstarted, 0 ended, 1 playing, 2 paused, 3 buffering, 5 cued.
- The position is read live (`getCurrentTime()`, seconds); there is no sync timestamp.
  Seeks don't pass through the store. The adapter learns of them from the `<video>`'s
  `seeked` event (listened for in the capture phase on `window`, since media events don't
  bubble; verified live) and checks the position every 500 ms as a fallback.
- **A player can stay stuck "loading"**: seen right after a join, player state 3
  (buffering) with the `<video>` at 0, `readyState` 4 and 130 s buffered, for about
  100 s while the session played on (2026-11-13). Local changes wait 3 s
  (`BUFFERING_WAIT_MS`) for a loading track and then go ahead. The position read then
  (0 if the loaded video isn't the queue item's, else where it stalled) was compared
  with a baseline that expected 3 s of playing, published as a seek, and again every
  3 s: a TIDAL host heard its song restart every 3 s after a YouTube Music listener
  caught up, until she started another song (verified live, fixed). Positions read
  while the track is loading are now never taken for a seek; after one, the baseline
  is re-anchored silently unless the user's own `seeked` event came in between.
  Tests: "A player stuck buffering …", "A player holding another video …".
- Durations in the queue are whole seconds ("3:22").
- **Covers** are on `yt3.googleusercontent.com` (`=w544-h544-…`), besides
  `lh3.googleusercontent.com` and `i.ytimg.com`. That host was missing from the app's
  CSP, so YouTube Music covers didn't show (verified live, fixed).
- **Republishing the queue:** selecting a song further down publishes the page's whole
  queue (`queue.replace`), each song described as YouTube Music found it (no ISRC, its
  own cover and album). Entries the session already has now keep the session's track
  (`state::stamp_added_by`, client and server); before, one click replaced every TIDAL
  cover and ISRC in the session.
- **Song end:** `SET_INDEX` to the next item, which starts about 0.6 s later.
- **End of the queue** (autoplay off): the player stops on the last track (state 0).
- **`Leave site?` dialog:** while a song plays, the page blocks unloading, which holds
  up the reload Attune attaches with. The controller confirms the dialog.
- **After a reload** the page restores its last song (the URL is `/watch?v=…`) and, with
  playback allowed, starts it, possibly behind an advertisement. `settle` pauses either.

**Advertisements**
- `store.getState().player.adPlaying` is true for the length of an advertisement
  (15 s seen, before a song). The song waits underneath in state -1.
- `player.isPlaying` follows the advertisement meanwhile; `pauseVideo()` pauses it.
- A seek during the advertisement moves the song, which then starts there.
- Afterwards the song starts by itself.
- **Handling:** the adapter sends an `Interruption` event when one starts and ends. The
  runtime steps out and rejoins after it (the user asked for this). Nothing the page
  does meanwhile is published, so a click during an advertisement is undone by the
  rejoin. A session change that arrives during one waits for it (up to 2 minutes).

**Autoplay, repeat, shuffle**
- Autoplay: `SET_AUTOPLAY_ENABLED bool`. Repeat: `SET_REPEAT mode`. Both are saved by the app.
- **Starting a song turns autoplay back on**, unless `hasUserChangedDefaultAutoplayMode`
  is set (`HAS_USER_CHANGED_DEFAULT_AUTOPLAY_MODE`, what the app's own toggle does). Attune
  leaves both alone and reports each change of `autoplay` as `Autoplay`, the app's own
  included. When the app moves on to an autoplay song after the session's last one, the
  adapter pauses it and sends `OwnAutoplay` (mocked: not seen live, the hidden window
  wouldn't load audio on 2026-12-05; recognised by the session's last song having nearly
  ended, autoplay on, and a song the session doesn't have now current).
- With autoplay off the autoplay list is still fetched (49 items) but not played.
- **A song's radio for `recommend`** (verified live 2026-12-05, signed out): `network.fetch("/next",
  { videoId, playlistId: "RDAMVM" + videoId, isAudioOnly: true })`, as "Start radio" asks.
  Its queue items (the same renderers as the queue's, nested deep in the watch page's tabs)
  start with the song itself; 20 more songs with lengths in 1.4 s. If it fails, the store's
  `automixItems` are used (they follow the app's own queue, not necessarily the song).
- Shuffle is a one-time reordering of the queue, not a mode. Nothing to switch off.

**Search**
- `networkManager.fetch("/search", { query, params })` with the "Songs" filter
  (`EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D`): 460 ms, 20 rows.
- A row has the video ID, title, and a byline whose links mark artists
  (`MUSIC_PAGE_TYPE_ARTIST`) and the album (`MUSIC_PAGE_TYPE_ALBUM`), then the length.
- **The ranking is poor:** for "Blinding Lights The Weeknd" the original was fourth,
  behind covers. The adapter scores every row (title, artist, album, length).
- Music videos (`MUSIC_VIDEO_TYPE_OMV`) have no album and no artist links; their byline
  is "Artist & Other • 2.1B views".
- Titles differ again: "Shoong! (feat. 리사 (LISA))".
- The network manager caches responses, so a repeated lookup costs nothing.
- **Most of a radio is music videos, and their titles aren't the songs'** (verified live,
  2026-11-15, signed out): a radio started from a song was 50 items, nearly all
  `MUSIC_VIDEO_TYPE_OMV`, named "Blinding Lights (Official Video)", "Take My Breath (Official
  Music Video)", "Starboy ft. Daft Punk (Official Video) (feat. Daft Punk)". The Songs search
  finds the songs, but the titles never matched: **24 of the 50 weren't found by another
  YouTube Music user**, the two users' report of "about every 4th song". Now a video's title is
  shared without its video tags (`stripVideoTags`, only for items that aren't
  `MUSIC_VIDEO_TYPE_ATV`), and matching ignores them too (older clients still send them).
  The music type is in `navigationEndpoint.watchEndpoint.watchEndpointMusicSupportedConfigs
  .watchEndpointMusicConfig.musicVideoType`.
- **The song may have a subtitle its video lacks:** the video "Sunflower", the song "Sunflower
  (Spider-Man: Into the Spider-Verse)". A title equal once bracketed parts are left out now
  matches, scored below an exact one, unless a part names another version ("Live", "Remix",
  "Acoustic", "Karaoke", "Sped Up" …).
- **An apostrophe throws the search off:** "Don't Start Now Dua Lipa" returned only covers and
  karaoke versions (the original not among 20 rows), "Dont Start Now Dua Lipa" the original
  first. The adapter searches without apostrophes first.
- With all three, the same radio's songs (looked up as from another service, IDs removed): 48
  of 49 found. The miss is an upload credited to "Kara's Flowers".
- **Featured artists named twice throw the search off.** For the session's "Get Lucky (feat.
  Pharrell Williams and Nile Rodgers)" by Daft Punk, Pharrell Williams, Nile Rodgers, the
  query "*title* Daft Punk Pharrell Williams" returned only covers and karaoke versions, so
  the song was reported missing. "Get Lucky Daft Punk", the full title with one artist, and
  the title with all three artists all found the original (ranked second, behind a cover).
  The adapter now searches the title without the "(feat. …)" part plus the main artist
  first, and the old query only if that finds no match.

**Waiting and echoes** (verified live against `WEB_REMIX 1.20261110.04.00` in Edge 157,
signed out, in an app window launched like Attune does, minimized through CDP; the adapter
was injected into the running page and driven step by step from outside; afterwards it
was disposed, the test queue cleared and the window restored)
- **Signed out plays fine.** Google's cookie screen ("Before you continue") came first in
  the fresh profile; "Reject all" leads to the app. No advertisement came up in these runs.
- **Timers while hidden:** visible, a 25 ms timeout took 26 ms; minimized and silent,
  about 1,000 ms. **Playing sound lifts it at once**, and selecting a song always starts
  it playing, so a paused join or advance runs its hold mostly unthrottled (25–33 ms
  timeouts right after). Unlike TIDAL, the paused hold is not where throttling hurts.
- **Where it does:** steps that start from a silent, hidden page. A paused advance took
  0.99 s with the new adapter and 2.0 s with the old one (waiting for the track and the
  hold's stable period, which is still a timer). Seeks, inserts, removals and pauses take
  1–8 ms either way (the change is visible at once). A play from silence took about
  280 ms in both: the sound lifts the throttling before the old polling noticed.
- **Hidden for more than 5 minutes** (and silent), Chromium also limits **chained** timers
  to one wake-up a minute: the sixth and later nested 25 ms timeouts took 21–60 s. A
  single timeout still took about 1 s. In that state a paused seek took 1 ms, a paused
  advance 2.0 s, and the user's seek on the `<video>` was published. Code that re-arms its
  own timer (the fallback checks, the 500 ms position poll) runs once a minute then;
  the waits don't depend on it. **Timers set by code that itself runs in a long timer
  chain inherit that limit:** a test script that slept between steps in the page made
  every adapter timer take 60 s (a paused join 55 s, a play wait 60 s, followed by a
  published `setPlaying` when the song finally started). Attune calls the adapter
  through `Runtime.evaluate`, which starts no chain.
- **User changes:** a seek on the `<video>` element was published after 21–190 ms
  through the `seeked` event (capture listener on `window`), so media events do reach
  it. The user's play and pause were published.
- **Echoes:** none, in five runs of join, seek, remove, play, pause and advance, plus
  inserts, with the window hidden. A song that played to its end during a test was
  published as an advance, as it should be.
- **Left to check live:** the signed-in server queue rewriting items some time after a
  store edit (new item numbers would be new entries, published as a replacement of the
  queue), and advertisements during a hold.

**Loading a long queue:** the adapter used to look up every song before starting the
current one; a 50-song playlist took about 20 s before anything played. Now the current
song is started (and held at the session's position) first and the rest is looked up
after: rejoining an 81-song playlist played in sync after 1.5 s; the rest followed 15 s
later (all found).

**Timings measured:** adapter ready 0.8–1.0 s after the reload; a 5-song snapshot with a
paused start 2.9 s (four searches); a queue edit 0–4 ms, or 450 ms with one lookup;
selecting another song 0.9–1.7 s.

### Open problems

1. **No ISRC.** The page doesn't expose ISRCs, and whether its search finds them wasn't
   tested. Lookups are by title and artist only.
2. **Covers and versions.** With a poor ranking and no ISRC, a cover with the same title
   and artist name can win. Album and length decide between candidates when the session
   carries them.
3. **Advertisements cost a rejoin.** After one, the session state is applied again. If
   the same song is still current that is a seek; otherwise the song is loaded, which can
   trigger another advertisement. Not yet observed how often that chains.
4. **A paused start is audible for a moment:** the song plays from 0 until it is paused
   and sought (a few hundred ms).
5. **Local-change suppression is partly time-based** (300 ms after a remote change).
6. **Server queue:** store edits aren't sent to the server queue. Effects across a
   reload or on other devices weren't tested.
7. **Signed out, age-restricted and region-blocked videos** weren't tested. Signed out
   (2026-11-18, four-client run) the player, search and queue work; the row menus need
   a visible window (their popups don't render while it's hidden).
7a. **Refusals are plain objects** (verified live 2026-11-18): looking up a 216-song list,
   `music/get_queue` answered 503 "The service is currently unavailable" (`backendError`)
   three times in a row. YouTube's network manager rejects with the response object, not
   an `Error`, so it wasn't a lookup failure: it failed the whole list ("applyOperation
   failed: [object Object]") and YouTube Music stopped following. Searches and queue
   fetches are now tried again after 1 s and 3 s; a refusal that goes on counts only for
   those songs (`fetchRetrying`). The same search worked again moments later.
8. **Podcasts and uploads** in the queue weren't tested.
9. **Other browsers:** only Edge was tested. Chrome and Brave take the same flags.
10. **Not done yet:** a session with TIDAL (one with Spotify was run live, `live_pair`), launching the
    browser from Attune (the code path exists, the test used a window started by hand).

## 5. Apple Music

Built and tested live against music.apple.com (MusicKit JS
`playback/AppleMusic-2646.4.0-external`) in Microsoft Edge 157, **signed out**, by attaching
over CDP and calling MusicKit directly. The Rust controller attached to it and ran a
session with YouTube Music (`live_pair`, Apple Music hosting). Not yet run signed in, with a
subscription, or from the Attune app itself.

**Covers** come from Apple's image hosts (`*.mzstatic.com`), which the app's content security
policy has to allow (`img-src` in `src-tauri/tauri.conf.json`). Assumed: added from the host's
name, not yet seen loading in the app.

### Why the web player and not the Windows app

The Windows app (Microsoft Store, `AppleInc.AppleMusicWin_1.1792.39942.0`) was examined
first and can't be used:

- It is native WinUI 3 / XAML on Apple's Windows ports of CoreFoundation, AVFoundation and
  CoreMedia. There is no Chromium and no page, so nothing to attach to over CDP.
- The player and queue (`Player`, `PlayQueue`, `PlaybackService`, `StartOrQueuePlaybackArgs`
  in `AMP.Services.dll`) are WinRT classes inside `AppleMusic.exe` only.
- The only interface it registers for other programs is the COM server in
  `AMPLibraryAgent.exe` (`AMP.Core.IAMPMusicLibrary`, described in `AMP.Core.winmd`). It
  covers the library database, fetches and play-count events, not playback or the queue.
- It ships FairPlay DRM (`CoreFP.dll`, `CoreKE.dll`, `CoreADI.dll`): injecting into it risks
  anti-tamper checks, and every Store update would break it.

### One-time setup

As for YouTube Music: Attune opens music.apple.com as an app window of an installed
Chromium browser, in a profile kept only for this (`%LOCALAPPDATA%\Attune\AppleMusicProfile`
with Edge; the browser and folder are chosen as in section 4,
or `ATTUNE_APPLE_MUSIC_PROFILE`), on debug port `9225`. **Apple's sign-in works in the
debugged window** (verified live by the user).

Without a subscription (or signed out) the web player plays only 90-second previews
(`currentPlaybackDuration` 90, audio from `audio-ssl.itunes.apple.com/…/AudioPreview…`), and
positions are preview positions. Everything below was verified with previews.

### Verified behaviour

**Where things live**
- `window.MusicKit.getInstance()`: the page's MusicKit v3 instance, with Apple's documented
  API: `setQueue`, `play`, `pause`, `seekToTime`, `skipToNextItem`, `changeToMediaAtIndex`,
  `playNext`, `playLater`, `playAt`, `stop`, `clearQueue`, `autoplayEnabled`, `repeatMode`,
  `shuffleMode`, `continuous`, `volume`, and `addEventListener` with `MusicKit.Events`.
- `instance.api.music(path, params)`: the catalog API, authorised with the page's developer
  token. **Works signed out.**
- `<audio id="apple-music-player">` in the document: its `currentTime` has milliseconds
  (MusicKit's `currentPlaybackTime` is whole seconds), and its media events can be caught on
  `window` in the capture phase.
- A same-origin iframe (`/includes/commerce/fetch-proxy.html`) also gets every script
  injected with `evaluate_on_new_document`. MusicKit isn't there, so the adapter waited 30 s
  for it and then reported an error. **It now runs only in the top frame.**
- `MusicKit.PlaybackStates`: none 0, loading 1, playing 2, paused 3, stopped 4, ended 5,
  seeking 6, waiting 8, stalled 9, completed 10.

**The queue**
- `instance.queue.items`: media items, the played ones first (history), the current one at
  `queue.position`. `queue._queueItems[i].isAutoplay` marks songs autoplay added.
- **`setQueue` puts a new queue object in place**, with new item objects, so the queue is
  always read from the instance.
- **One ID that `setQueue`, `playAt` or `playLater` can't find fails the whole call**
  (`MKError [mk-007] NOT_FOUND`) and changes nothing. The adapter adds songs one at a time
  when a batch fails.
- **`setQueue({ startPlaying: false })` loads nothing**: `position` is -1, the state is
  stopped, and a seek does nothing. A song can't be loaded paused.
- `setQueue({ songs, startPlaying: true, startTime })` starts at a position.
- `queue.remove(index)`, `playAt(index, { song })` and `playLater({ songs })` edit the queue
  in place without touching the current song, and keep the other item objects. The same
  song twice is two objects, so entry IDs are kept per item object (a `WeakMap`).
- `changeToMediaAtIndex(index)` makes an item current and starts it from 0, playing.
- `stop()` and `clearQueue()` empty it.
- Items carry full catalog data: `attributes.isrc`, `name`, `artistName`, `albumName`,
  `durationInMillis`, `artwork.url` (a `{w}x{h}` template), and the artists' IDs in
  `relationships.artists`. **The credit is one string** ("Daft Punk, Pharrell Williams & Nile
  Rodgers", with three artist IDs). The adapter splits it only when that gives as many names
  as there are artists, so "Simon & Garfunkel" stays one name.

**Lookups**
- `/v1/catalog/{storefront}/songs?filter[isrc]=…` finds every release of a recording. "Get
  Lucky" gave five (the album, an anniversary edition, three compilations), so the one on
  the same album wins, then the closest length, then Apple's first.
- `/v1/catalog/{storefront}/search?types=songs` for songs without an ISRC hit, with the same
  title rules as the other adapters (remaster and featured-artist tags dropped).
- Songs the storefront can't play have no `playParams` and are skipped.

**Playback**
- **Seeks are debounced by about 250 ms, and a new seek cancels the one waiting.**
  `seekToTime` resolves when the seek is carried out or cancelled; seeks landed 250–340 ms
  after the call. The hold re-seeked every 250 ms, so each retry cancelled the one before
  and none landed: an advance took 10 s and stayed at the song's start. Fixed: a seek is
  asked for only when none is on its way, aimed 250 ms ahead. The advance now takes 1.2 s.
- **Signed out, `continuous` is off, and the player stops after every song** (`ended`, then
  `stopped`, `nowPlayingItem` gone) instead of moving to the next. With `continuous = true`
  it advances. `prepareForSession` turns it on and keeps it on.
- At the end of the queue the player stops; the adapter reports that as a pause.
- **Muting the `<audio>` sets MusicKit's volume to 0 and saves it as the user's volume**
  (`localStorage["music-app-pref:volume-pref-for-user-undefined"]`); unmuting doesn't bring it
  back. The adapter mutes the element while it starts a song that should end up paused (so
  its first moments aren't heard), then puts MusicKit's volume back. Before that fix, a
  paused join left the page silent.
- The page's own controls (play, pause, next, a "Play" tile) go through the same instance;
  the adapter saw each as the user's change.
- While the window was hidden, the page's timers were throttled hard even while it played (a
  1 s wait took 1.9 s, and much longer once the preview had ended). Waits react to MusicKit
  and media events, as in the other adapters.

**Live session with YouTube Music** (Apple Music hosting, local server)
- Attaching: bridge ready 1.3–3 s after the reload.
- Starting a three-song list in Apple Music: YouTube Music had all three, with the same entry
  IDs, a moment later. (It then stepped out for an advertisement and resynced.)
- Pause in YouTube Music, skip in Apple Music, seek to 1:00 and skip in YouTube Music: the
  other side followed each, within 0.3–0.5 s.
- Joining a session paused at 0:20: paused there 1.8 s later, silent, volume unchanged.

### Open problems

1. **Previews only without a subscription.** Nothing was verified with full songs: whether
   `continuous` is on by default, whether autoplay comes back, whether seeks behave the same
   on full (HLS) streams.
2. **Signed in** (verified to work in the debugged window), the adapter hasn't run yet.
3. **Shuffle** (verified live 2026-11-14): `shuffleMode = 1` reorders everything after the current song in `queue.items` (the current song stays), and `shuffleMode = 0` **puts the old order back**. During a jam the adapter waits 600 ms, shares the shuffled order, switches the mode off and writes the shuffled order back with `writeUpcoming` (the current song plays on). Mocked; not yet seen in a jam, as the test account only plays previews (see 4). A repeat press (`repeatModeDidChange`) is reported as `playback.setRepeat` and `repeatMode` is set back to 0.
4. **Previews are an interruption** (2026-11-14): signed out (`isAuthorized: false`) or with `previewOnly`, or when the audio is an `AudioPreview` clip, the adapter reports `Interruption { active, reason: "preview" }` before reporting anything else, so a preview ending (90 s in) can't look like the song ending and move everyone on. The runtime steps out with a notice and rejoins once full songs play (`authorizationStatusDidChange` triggers a check). Verified live: the first report came during `prepareForSession`, before the runtime listened, and was lost; it's now sent again after each remote change while previews last.
4. **Library songs** (`i.` IDs, uploads) and music videos in the queue weren't tested.
6. **Autoplay** (verified live 2026-12-05, signed in, storefront `de`): MusicKit's own
   autoplay goes through `music.services.itemLoader`. `createAutoplayStation([{ id, kind:
   "song" }], {})` resolves to `{ station }` (`ra.cp-<id>`, 670 ms; `POST
   /v1/me/stations/continuous`), and `loadStationNextTracks(station, { limit: 10 })` to ten
   media items with ISRCs and lengths (700 ms; `POST /v1/me/stations/next-tracks/<id>`).
   Neither touches the queue. `recommend` uses them (mocked; the calls were made by hand in
   the page) and returns `[]` signed out. The switch is `autoplayEnabled`, and
   `autoplayEnabledDidChange` reports a change, which the adapter only reports. **With
   autoplay on, MusicKit appends its songs to the queue straight away** (ten, each
   `isAutoplay: true` in `queue._queueItems`; verified live). They're not the session's;
   should one start, the adapter pauses it and sends `OwnAutoplay` (mocked).
5. **Storefronts**: lookups use the page's storefront; a song missing there is unavailable.
6. **Local-change suppression is partly time-based** (300 ms after a remote change).
7. **Not done yet:** a session with TIDAL or Spotify, and connecting from the running app.

## 7. Finding songs: one matcher for every service (2026-11-15)

Until now every adapter had its own copy of the lookup: one to three queries, the first query
with any acceptable result won, and a candidate had to have **exactly** the same normalized title
and an artist in common, then album and length broke ties. The copies drifted apart (the YouTube
Music fixes of the same day helped only YouTube Music), and every new way of naming a song
("Official Video", a subtitle, "Pt. II") was another regular expression in four places.

Now `core/src/adapters/matcher.js` finds songs for all four (see BRIDGE_ARCHITECTURE.md, "Finding
songs"). What changed in behaviour:
- **Titles are parsed, not stripped**: name, featured artists, version, subtitle, video tags.
  "(Live)", "(Remix)", "(Acoustic)", "(Taylor's Version)", "(Part 2)" keep songs apart; remasters,
  "Radio Edit", subtitles ("(From “Top Gun: Maverick”)") and video tags don't. "Artist - Song", as
  videos are often named, drops the artist.
- **Scored, with few hard rules.** Only another version or no artist in common rules a candidate
  out. Names in two scripts ("米津玄師" and "Kenshi Yonezu") can't be compared, so the same name at
  the same length to 2 s counts instead.
- **"Prince" is "Prince & The Revolution", "Shawn Mendes Covers" is not Shawn Mendes** (seen live
  among YouTube Music's results): a longer name must continue with "and …" or "with …".
- **A different ISRC only counts against** (re-releases can get a code of their own); it used to
  rule the candidate out.
- **All queries are ranked together** unless one gives a confident match (85).
- **Length is a hard limit: more than 4 s off is another cut**, even with the same name, artist
  or ISRC. Sync is by position, so a music video (263 s for the 202 s "Blinding Lights", its
  intro included) or a radio edit would leave its listeners that far apart all song long. The
  same recording differs by up to about 2 s between services (YouTube Music rounds to whole
  seconds). A first version let videos match their songs at a lower score; that was wrong.
- **A name of symbols only** (".", "?", "…") is kept as written. Turned into words it was empty,
  and an empty name matched nothing, not even itself: a Spotify host's song titled "." was
  "isn't available here" on TIDAL (seen live 2026-12-09). Whether each service's search finds
  such a song is not checked yet.
- **Recorded searches** (`core/tests/corpus/youtube-music-search.json`): 77 songs, YouTube
  Music's real answers to every query (signed out, 2026-11-15), each result checked by hand: 27
  as TIDAL and Spotify describe them (some from a user's log) and the 50 music videos of a radio.
  Of the radio's 50 music videos, 35 run 10–60 s longer than their songs and now match
  nothing (`note` in the file); the rest, and all 27 songs from other services, are found
  correctly. A query the matcher asks that isn't
  recorded fails the test, so record again after changing the queries. Other services' searches
  aren't recorded yet (their test accounts need signing in).

**Songs listeners found** (`tracks.found`): each client reports the ID its service found for songs
queued from another service, and an ISRC the song lacked; the server keeps the first per service
and sends the rest of the session what is new, and everything with `session.joined`. A later
joiner on the same service then loads those songs without searching (tested with a fake TIDAL
host, a Spotify listener and a second Spotify listener joining later). It matters most for late
joiners, reconnects and the rest of a long list; everyone who is already in a session looks the
first songs up at the same moment. Negotiated in the handshake (`features: ["foundTracks"]`), so
an older server or client never sees it. Needs the server deployed.

**Artist names in other scripts** (verified live, 2026-11-15, all four signed in or signed out
as noted):
- **YouTube Music** names artists in the request's language: the same video is by "米津玄師"
  with `hl: "ja"`, "Kenshi Yonezu" with `hl: "en"`, "BTS (방탄소년단)" with `hl: "ko"`. The app's
  network manager always uses the page's language, so the adapter asks YouTube's API directly
  with the page's client settings and only `hl` changed (`searchSongsIn`).
- **Apple Music** names them by storefront: song 1537460612 is by "米津玄師" in `jp`, "Kenshi
  Yonezu" in `us` and `de`; "Dynamite" by "방탄소년단" in `kr`. `l=ja` in the US storefront
  changes nothing. Catalog IDs are the same everywhere, so one `songs?ids=` lookup in the right
  storefront. Kanji alone needs both: the Japanese catalog calls 周杰倫 "Jay Chou", the
  Taiwanese one "周杰倫".
- **Spotify** (signed in) names artists in the app's language only ("Kenshi Yonezu", "BTS",
  "Jay Chou" in English, also for a query in Japanese). The GraphQL loader ignored every
  per-request language tried (headers, `accept-language`, `locale`). Calling Spotify's API with
  the session token and another language would work, but takes the user's token out of the app
  and breaks with the next client; not done.
- **TIDAL** (signed in) has one name per artist ("Kenshi Yonezu"), whatever the country code
  or locale, and no other names among the artist's attributes. It also romanizes some titles
  ("Kanden", "Shinigami" for 感電, 死神), which no artist name can make up for. Its ISRCs do:
  Spotify and Apple Music look them up.
- Where nothing gives other names, the fallback stays: the same title at the same length to 2 s.

**Music videos in a YouTube Music queue are swapped for their songs during a session.** A radio
is mostly music videos, and with the length limit nobody on another service could play them in
step. So the adapter replaces each music video the user puts in the queue (a radio, a video
queued, the queue a session is created from) with its song before sharing it: the song YouTube
Music links to the item (`counterpart`, signed in), else the song a search finds with the same
name, artist and version, no longer than the video (`matcher.songForVideo`). Videos the session
put in the queue are left alone (another listener's choice), a video without a song stays (it's
missing for listeners elsewhere), and the current item is swapped only in its first 15 s (later
the song would start over). Verified live (signed out, 2026-11-15): of a radio's 50 music videos,
49 were swapped (the 202 s "Blinding Lights" for the 263 s video, and so on), and no video was
ever shared. Signed out there are no `counterpart`s, so every one was searched.

How it stays fast, without waiting on timeouts (the first version shared after 7.6 s and let
the video play meanwhile):
- **The current video is held the moment it appears**: checked on every store change, before the
  150 ms debounce, and paused while it is still loading. Live: paused 71 ms after it was
  selected, 0 ms in. If it has no song it plays on (`playVideo`).
- **It is looked up alone**, its queries at once (not one after the other), and its song is
  started at once (selected at 0.79 s).
- **The first song is shared alone, right away** (0.88 s): videos further down that wait for
  their songs aren't reported meanwhile (`waitsForSong`), so the list can be shared without them.
  Each joins the session once swapped (here the other 24 at 4.8 s), the next five first, then the
  rest; a video found to have no song joins as it is.
- **Nothing waits for the song to load**: it starts at 0, playing, so the share needs no position
  read (the 3 s "still loading" wait and a 10 s wait for the song were dropped), and it goes out
  directly rather than through the debounce, which the new song's loading kept postponing (1.3 s).
- **Songs found are remembered** in the page's storage (`attune.songOfVideo`, up to 2,000), so a
  radio played again, or after a reload, needs no lookups. Videos without a song are only
  remembered until the page reloads.

Not verified live: that the song plays on smoothly after the swap. YouTube stopped streaming to
the automated windows used for testing (videos and songs alike, also without the adapter and in a
fresh profile: the player endpoint said OK with 18 streams, the media never loaded), so only the
adapter's own steps were timed.

**Entry keys include the video** (found while testing the swap): queue numbers start again after a
clear, and a new list as long as the old one ends on the same `nextQueueItemId`, so the restart
went unnoticed and each new item took the entry of the old one with its number. Starting a 50-song
radio over a 50-song session queue then looked like no change and wasn't shared. Fixed: the key is
the generation, the number and the video ID. Test: "A new list as long as the old one is shared
too".

No outside lookup service (song.link and the like) is used: listening data stays between the
music services and the session.

## Four clients in one session (live, 2026-11-14)

TIDAL (host), Spotify, YouTube Music (no subscription) and Apple Music (signed out:
previews) in one session on a local relay, driven with `live_pair` (`daemon … tidal spotify
youtube apple`; `status`, `compare`, `control`, `repeat`, `remove`, `leave`) and by clicking
each app's own buttons through `eval`. Apple Music stepped out (previews) throughout.

| Scenario | Result |
|---|---|
| Join: TIDAL creates, the others join (Spotify 2 s, YouTube Music 17 s, Apple Music 19 s) | ✓ (after the Spotify 80-song fix) |
| Song end (session resumed 5 s before the end) | ✓ all moved on together, within 0.4 s |
| Play/pause from Spotify, YouTube Music | ✓ |
| Seek: YouTube Music +30 s button, Spotify's bar, TIDAL's bar | ✓ within 0.2 s (Spotify's bar ignores synthetic clicks; set through its range input) |
| Next from Spotify, YouTube Music, TIDAL | ✓; YouTube Music's Next landed on a song only TIDAL has: the others waited, rejoined at TIDAL's next |
| Repeat button in each app toggles the session's repeat | ✓ Off → One → Off → One; every app's own repeat back off |
| Repeat one at the end of a song | ✓ everyone restarted it, nothing skipped |
| Shuffle in TIDAL, Spotify, YouTube Music | ✓ after the fixes above: new order everywhere, queues equal, current song uninterrupted |
| Host locks: listeners' pause, Next, shuffle, repeat | ✓ undone in the listener's app, session unchanged, one notice per 20 s |
| Locked: host's Next; a song ending (YouTube Music reported first) | ✓ |
| Unlock: a listener's pause and play | ✓ |
| Remove from Attune's queue (UI path) | ✓ (once: Spotify's apply hung, see Spotify 9) |
| Step out, host skips, resync | ✓ back in step |
| Host leaves a locked session | ✓ Spotify (longest present) hosts, session opens up |
| Empty session: Spotify presses play | ✓ its 81 songs became the session's, YouTube Music followed |

Also seen: TIDAL (once YouTube Music) report a small seek a moment after a remote pause or
seek, as their position settles. Within tolerance of the session, so the runtime drops it as
an echo. YouTube Music ads couldn't be triggered on demand; the ad interruption is unchanged
and mock-tested.

## 6. Preventing these problems instead of patching them

1. **Per-provider IDs in tracks.** Add an optional `providerIds: { tidal?: string, spotify?: string, youtube?: string }` to `TrackDescriptor` (a later protocol version; protocol 2 added only the replace's `playback`). Whoever has the track fills its own ID; same-provider clients skip search entirely, and others fill theirs in after a successful lookup. This fixes TIDAL problems 1 and 2 for same-provider groups and cuts search load in general. Unknown fields are dropped by v1 clients, hence v2.
2. **Record real traces to build mocks.** A debug mode in the adapter that records every store action and state diff (or PlayerAPI event) with timestamps during a scripted live run (load a queue, pause, seek, skip, song end). Mocks built from these traces behave like the real app. The paused-join bug passed its first fix because the mock was "politer" than TIDAL.
3. **Tag our own dispatches instead of time windows.** If the store lets us add a marker to actions (or we wrap `dispatch`), state changes caused by Attune can be told apart from the user's exactly, replacing the 300 ms and 5.5 s suppression windows. Partly done for TIDAL: the comparison base is reset after each remote change, and a position jump to where our last seek should land is recognised as ours. Wrapping `dispatch` alone can't do it there, as the app's sagas dispatch past it.
4. **Read the clients' own code more.**
   - Look for the action creators the app uses itself: its playback state machine, a queue "clear current" action, ISRC search, batch lookups, autoplay settings.
   - Prefer the app's own intent actions over raw state writes.
   - Keep a short list of the action types and fields each adapter depends on, and check them at start-up. Fail loudly with "this TIDAL version isn't supported yet" instead of misbehaving.
5. **A shared contract test suite.** The same scenarios run against every adapter's mock:
   - local change published, remote change not echoed
   - paused join stays paused
   - missing current or upcoming song
   - incremental edits keep the song
   - track-start reset isn't a seek
   - lookups one at a time
   A new adapter is done when it passes the suite *and* a scripted live run.
6. **A shared "hold until stable" helper.** TIDAL's adapter now has `holdUntil({matches, correct, stableMs, timeoutMs})`, used by `startLoadedTrack` and `settle`: it re-applies the target state until it holds. It is checked on every store change, not only on a timer (background timers run once a second). Spotify and YouTube Music now carry their own copies, together with `waitFor` and `waitUntilQuiet`, each on top of a "something changed" source (`watchPlayer`, `watchPage`). They differ only in that source, so move them into a small shared library injected with each adapter, where each adapter supplies its source.
7. **Capability flags per adapter.** For example: `incrementalQueue`, `canUnloadTrack`, `fullQueue`, `providerIds`. Then the runtime can choose operations, such as avoiding full replacements, instead of discovering failures at runtime.
8. **Drift measurement (phase 7d).** Measuring each client's real position against the session shows timing problems (load delays, lost seeks) as numbers, not anecdotes.
9. **A neutral state.** Proposed by the user; **done for TIDAL and Spotify**. Adapter contract:
    - **`settle({pause})`** runs right after attaching. It waits until the app has finished restoring itself (queue and play state unchanged for 1 s, or 3 s while empty, at most 8 s), then pauses and holds the pause for 1.5 s, which catches a late auto-resume. The queue is kept. `BridgeController::initialise` calls it.
    - **`prepareForSession()`** runs when entering a jam. It turns off shuffle (without reordering) and repeat, and returns the user's values. Autoplay is only read (2026-12-05: the user didn't want Attune changing it; catching the apps' own autoplay songs made switching it off unnecessary). The runtime reads `autoplay` / `autoPlay` as the user's setting (see "Autoplay" in BRIDGE_ARCHITECTURE.md).
    - **`restoreAfterSession(previous)`** puts them back on every way out. Leaving, quitting Attune (Tauri's exit event, at most 3 s) and a failed create or join were verified live or in tests; the runtime does this in `prepare`/`restore`.
    - **Left out: clearing the queue.** "Start a jam with your current queue" needs it, joining replaces it anyway, and TIDAL can't safely unload the current track (TIDAL problem 4).
    - **Caveats:**
      - TIDAL saves these settings. If Attune crashes mid-jam, they stay off until changed by hand. A fix would be to save `previous` in Attune's settings and restore it on the next start.
      - Turning shuffle back on *during* a jam is undone at once (see open problem 3).
10. **Version awareness.** Record the client version (Electron/app version from CDP `Browser.getVersion` or the exe) with each live verification above, so a client update that breaks something is recognisable.

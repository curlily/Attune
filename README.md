# Attune

Listen together across music services. Everyone keeps their own music app
(TIDAL, Spotify, YouTube Music or Apple Music); Attune follows play and pause,
seeking, skips and queue edits there and mirrors them to everyone else in the
session, whichever service they use.

## Download

Attune runs on Windows. Get the installer from
[curlily.github.io/Attune](https://curlily.github.io/Attune/) or the
[releases page](https://github.com/curlily/Attune/releases). Installed copies
offer new versions themselves.

## Getting started

1. Open Attune and connect your music app.
2. **Create a session**, or **join** one with the four-letter code someone shared.
3. Share your code or link with whoever should listen along: **Copy code** or
   **Copy link**, shown while you're alone in the session.

Attune then lives in the tray. Its icon shows the session at a glance: a green dot
in sync, an amber ring catching up, reconnecting or waiting for the next song, a red
cross out of sync, a grey bar stepped out.

## Music apps

### TIDAL and Spotify

Attune connects to the desktop app. If it's already running, Attune restarts it
once so it can connect.

### YouTube Music

YouTube Music has no desktop app, so Attune opens it in a window of an installed
browser (Microsoft Edge, Google Chrome or Brave) with a browser profile of its
own. It uses your default browser if it's one of these. Your normal browser
windows and profile aren't touched.

Choose **Open** next to YouTube Music and sign in to your Google account in the
window that opens; the sign-in is remembered. It also plays signed out.

Without a subscription YouTube Music plays ads. During one, Attune steps out of
the session and rejoins when it's over, so you may come back a little into the
song the others are hearing.

### Apple Music

Attune uses Apple Music's web player (music.apple.com), opened the same way as
YouTube Music. The Windows app from the Microsoft Store can't be connected to.

Choose **Open** next to Apple Music and sign in with your Apple ID in the window that
opens; the sign-in is remembered. Without a subscription (or signed out) Apple
Music plays only previews: Attune then steps out, says so, and follows again once
full songs play.

## Overlay

While you're in a session, a small notification in a corner of the screen tells you
what happens, even over a full-screen game: "Paused by Lily", "Sam joined", "Stepped
out: ad". It never takes focus and clicks go straight through it.

- **Flash** (default) shows each event for a moment. **Persistent** keeps a small
  one up for the whole session, showing what's playing between events.
- Every event shows at once. When several come close together, up to three stack,
  the newest on top and the older ones smaller and fainter.
- Optional song cards show the new song's name and cover when it changes.
- With the **Match** theme it takes the music app's colours.

Settings → **Overlay** sets when it shows (only over full-screen apps, whenever
Attune is hidden, or always), the corner, how long events stay up, which events to
show, and has a test button. It never covers Attune's own window.

## Discord

While a music app is connected and the Discord desktop app is running, your
profile shows **Listening to** your music app and the song, with its artists,
cover and a progress bar. Turn it off in Settings (**Show on Discord**).

**Listen along button** (off by default) adds a button to that status while
you're in a session. It opens the download page with the session's code, which
starts Attune and joins, or offers the download to anyone who doesn't have it.
Anyone who can see your status can then join, so it stays off unless you turn it on.

Attune talks to the Discord app on your computer, as the "Attune" application.
No Discord account is linked, and without Listen along the join code is never
part of your status.

## Settings worth knowing

- **Start with Windows**, and **Start your music app too**: Attune opens your
  last music app and connects to it when Windows starts.
- **Allow others to change what's playing** (on by default): counts while you
  host. When it's off, only the host changes playback and the queue.
- **Remove songs not everyone has**: drops queued songs someone in the session
  can't play.
- **Theme**: Attune's colours, or **Match** your music app's.

## Bug reports

Settings → **Save log** writes what happened since Attune started to
`Downloads\Attune log <date> <time>.txt` and shows it in Explorer: what you did,
what the music app reported, every change the session made or received, sync
states, reconnects and every error you saw. The log lives in memory (up to
16 MB) and is saved only when you ask. It has song titles, names and the join
code, but no rejoin secrets or server address.

## Privacy and security

- **What's shared:** the relay gets your name, a random ID for your installation,
  which music service you use, and the session's queue and playback. It passes them
  to the people in the session, keeps them in memory only and forgets them when the
  session ends. Its logs hold that random ID, but no names, songs or join codes.
  There are no accounts and no tracking.
- **Your music accounts** stay in the music apps. Attune never sees a password.
- **The debug port:** Attune controls a music app through Chromium's remote debugging
  port, which only programs on your own computer can reach. While the app runs with it,
  any of those programs could control the app and the account signed in there, as
  Attune does. It stays open until you close the music app, even if you quit Attune
  first.
- **Private interfaces:** Attune relies on parts of the music apps that aren't meant
  for others. An update of theirs can break it, and it isn't affiliated with or
  endorsed by any of them.

Found a security problem? See [SECURITY.md](.github/SECURITY.md).

## How a session works

- **Join code:** four letters (like `KWPZ`; no `I` or `O`). Anyone with the code
  can join; there are no accounts. Codes are short, so the server allows only a
  few failed join attempts per IP address per minute.
- **Rejoin secret:** each participant also gets a private secret. Reconnecting,
  or rejoining after restarting Attune, uses it to take the same seat back, so
  knowing the code and someone's client ID isn't enough to take their place.
- **Clock:** clients measure how far their clock is from the server's and how
  long messages take, so a seek that took 80 ms to arrive lands 80 ms further
  into the song.
- **One order for everyone:** the server numbers every accepted change. Clients
  apply changes in that order and fetch a snapshot if they ever miss one.
- **Conflicts:** playback changes (pause, seek, skip) simply apply. A queue edit
  based on an outdated queue is undone on the client that made it.
- **Songs a service doesn't have:** each client reports songs its service can't
  find as soon as they're queued, and everyone sees who is missing what. If
  nobody listening can play the current song, the server skips it.
- **Host:** whoever creates the session hosts it; if they leave, whoever has been
  in it longest takes over. The host's **Allow others to change what's playing**
  decides whether everyone else may change playback and the queue.
- **Autoplay:** when the last song in the queue starts and the host has autoplay
  on, the song the host's music app would play next is added after it, so
  everyone moves on to the same song. Like the apps, it plays on through that
  song's radio list. It's the music app's own autoplay setting: the host
  switches it with the button next to repeat or in the app, and Attune never
  changes it otherwise. Switching it off takes effect at once and takes the
  song it added back out.
  Listeners' own autoplay doesn't count: should their app start a song of its
  own after the last one, Attune pauses it and puts the session's song back.
  Works with every supported service as host; Apple Music needs a signed-in
  subscription.
- **Stepping out:** stop following (and resync later) without leaving. Songs you
  can't play then no longer count.

## Limitations

- Sessions live in the server's memory: restarting the server ends them.
- The music apps' own shuffle and repeat stay off during a session. Shuffling
  reorders the shared queue like any queue edit. Repeat is the session's and
  covers one song; there's no "repeat all" yet.
- Concurrent queue edits aren't merged: the later one is undone.
- Timing depends on the network and on how fast each app loads a song, so
  listeners can be a little apart.

---

## Development

| Crate / folder | What it is |
|---|---|
| `protocol/` (`attune-protocol`) | The session protocol: data model, WebSocket messages, pure state transitions, and the coordinator that decides what's accepted. No I/O. |
| `core/` (`attune-core`) | Desktop library: the CDP bridge into music apps (`BridgeController`), the JavaScript provider adapters, the WebSocket client and the session runtime. |
| `relay/` (`attune-relay`) | The relay's logic: sessions, seats, join codes and limits around the coordinator. No I/O. |
| `worker/` (`attune-worker`) | The public relay: `attune-relay` on Cloudflare. |
| `server/` (`attune-server`) | `attune-relay` as a native WebSocket server, for local use and tests. |
| `src-tauri/`, `src/` | The Tauri desktop app: commands, settings, tray, overlay and Discord (Rust); the UI (Svelte 5 + Vite). |

### Running it

You need Windows, [Node.js](https://nodejs.org) 22, stable
[Rust](https://rustup.rs) and
[Tauri's prerequisites](https://tauri.app/start/prerequisites/) (the Microsoft C++
Build Tools and WebView2).

```sh
npm install
cargo run -p attune-server   # a local relay, in a terminal of its own
npm run tauri dev
```

### Checks

The Rust checks need the built page: run `npm run build` once first.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo test --workspace
npm test
npm run check
```

`cargo test` covers the coordinator rules, the client against a test WebSocket
peer, the session runtime with fake music apps, and the real server driven by the
real client (`server/tests/e2e.rs`). `npm test` runs the adapter tests against
mocked music apps, and `npm run check` type-checks the UI. None of these replace a
live test with the real apps. CI runs them on every push to master.

To check the Discord status against a running Discord app:

```sh
cargo test -p attune --lib discord::live -- --ignored --nocapture
```

### Running the relay

```sh
cargo run --release -p attune-server
```

It serves `ws://<host>/ws` (sessions) and `http://<host>/healthz` (returns `ok`).

| Setting | Default |
|---|---|
| `ATTUNE_BIND` or `--bind <addr>` | `127.0.0.1:8787` |
| `ATTUNE_MAX_PARTICIPANTS` | `16` |
| `ATTUNE_RECONNECT_GRACE_SECS` | `60` |
| `ATTUNE_JOIN_ATTEMPTS_PER_MINUTE` | `10` (failed joins per IP address) |
| `ATTUNE_MAX_CONNECTIONS_PER_ADDRESS` | `50` (`0` turns the flood limits per IP address off) |
| `RUST_LOG` | `info` |

A session ends when its last participant leaves, its reconnect grace period
expires, or the server restarts. Logs never contain join codes, rejoin secrets or
track data. Behind a reverse proxy every client shares the proxy's address and so
one join-attempt limit; raise `ATTUNE_JOIN_ATTEMPTS_PER_MINUTE` there, and turn the
flood limits per address off unless the proxy is on the same computer.

Floods are cut off, far above what people do: a participant may send 300 messages
at once and 2 a second after that (a 1000-song playlist counts as 9), an address
3000 and 5 a second, where each connection counts as 20. Past that the connection
closes with `rateLimited`, and can come back once some of it has refilled.

The desktop app's default relay comes from `ATTUNE_DEFAULT_SERVER_URL` at build
time: an Actions secret for releases, and for local builds the git-ignored
`.cargo/config.toml`:

```toml
[env]
ATTUNE_DEFAULT_SERVER_URL = "wss://<relay>/ws"
```

Without it, builds use a local relay (`ws://127.0.0.1:8787/ws`).

The address is also saved in each user's settings. After moving the relay, put
the old address in `ATTUNE_PREVIOUS_SERVER_URLS` (same places, comma-separated):
the next version then switches apps that still have it, and leaves relays people
chose themselves alone.

#### Deploying

The public relay runs on Cloudflare's free plan: [`worker/`](worker/) is a Worker
that passes every WebSocket to one Durable Object, which holds the sessions in
memory. It speaks `wss://` and needs no server to look after. From `worker/`:

```sh
npx wrangler@4 login        # once
npx wrangler@4 deploy       # prints the address; clients use wss://<address>/ws
npx wrangler@4 rollback     # back to the previous version
npx wrangler@4 tail         # live log
```

The build needs `rustup target add wasm32-unknown-unknown`. Check a deployed relay
with `cargo run -p attune-core --example remote_check -- wss://<address>/ws`.

Deploying ends every session, and so does Cloudflare restarting the object, which
it does now and then. The settings above except `ATTUNE_BIND` and `RUST_LOG` work
as [variables](https://developers.cloudflare.com/workers/configuration/environment-variables/)
in `worker/wrangler.toml`. The free plan's limits are per day: 100,000 requests (a
connection is one, and so are 20 messages from clients) and 13,000 GB-seconds (the
object uses at most 10,800).

`npx wrangler@4 dev` runs it locally, on the same port as `attune-server`;
[`worker/test.mjs`](worker/test.mjs) tests it.

### Releases

From Git Bash on a clean, up-to-date master:

```sh
scripts/release.sh 0.2.0
```

It sets the version in `tauri.conf.json`, `src-tauri/Cargo.toml` and
`package.json`, commits, opens your editor for the tag message (the first line is
the title, the rest the notes shown in the update offer) and pushes master and the
tag. [`release.yml`](.github/workflows/release.yml) then builds, signs and
publishes the NSIS installer.

Installed copies check for a new release a few seconds after starting and offer
**Update and restart**, **Later** or **Skip this version** (during a session only a
dot on Settings says so, and the offer opens from there); nothing is downloaded
before the user chooses. Updates are signed, and the app refuses one that doesn't
match the public key in `tauri.conf.json`.

The repository needs these Actions secrets:

| Secret | What |
|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | The update signing key (`npx tauri signer generate`) |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Its password (empty if it has none) |
| `ATTUNE_DEFAULT_SERVER_URL` | The relay release builds connect to by default |
| `ATTUNE_PREVIOUS_SERVER_URLS` | Optional: its old addresses, which the app replaces in saved settings |

Keep a backup of the signing key: without it, installed copies can't update and
would have to install the next version by hand.

The installer also carries Attune's licence and those of everything built into it:
[`scripts/notices.mjs`](scripts/notices.mjs) collects them on every build. It stops the
build when a new package has no licence text, and says which.

The cat is drawn once, in [`src/lib/cat.ts`](src/lib/cat.ts). After changing it, run
`node scripts/render-icons.mjs`: it renders the app icons, the tray pictures (one per
display scaling, 16 to 32 px) and the site's icon, and writes the cat into the
installer pages and the site. Then render the installer images as below.

The installer's sidebar and header images are HTML in
[`src-tauri/installer/`](src-tauri/installer/), rendered to the BMPs NSIS needs by
`scripts/render-installer-images.sh`; commit the BMPs after changing the HTML.

The download page is the static site in [`site/`](site/), published by
[`pages.yml`](.github/workflows/pages.yml) when it changes. Its download button
finds the latest installer through the GitHub API, falling back to the releases page.

## License

Copyright (C) 2026 Lily. Attune is free software under the
[GNU Affero General Public License, version 3](LICENSE). The music services' names and logos belong to their owners.

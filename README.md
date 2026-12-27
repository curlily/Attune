<img src="site/assets/icon.png" alt="" width="96">

# Attune

Listen together across music services. Everyone keeps their own music app (TIDAL,
Spotify, YouTube Music, Apple Music or SoundCloud), and Attune keeps you all on the
same song at the same moment. Play, pause, seek, skip or change the queue in your app,
and it happens for everyone.

Free, no account, no tracking. For Windows 10 and 11.

**[Download](https://curlily.github.io/Attune/)** ·
[Getting started](#getting-started) ·
[Privacy and security](#privacy-and-security) ·
[Run your own relay](#run-your-own-relay) ·
[Build it yourself](#build-it-yourself)

## Getting started

1. Get the installer from the [download page](https://curlily.github.io/Attune/) or
   the [releases](https://github.com/curlily/Attune/releases/latest). It has no paid
   Windows certificate, so Windows may say "Windows protected your PC": choose
   **More info**, then **Run anyway**.
2. Open Attune and connect your music app.
3. **Create a session**, or **join** one with the four-letter code someone shared.

Attune then lives in the tray and offers new versions itself.

## Music apps

| Service | Where it plays | Good to know |
|---|---|---|
| TIDAL, Spotify | Their desktop apps | If the app is already open, Attune restarts it once to connect. |
| YouTube Music | A browser window of its own | Works signed out. After an ad, you catch up with the session. |
| Apple Music | A browser window of its own | Full songs need a subscription. With previews only, you step out. The Microsoft Store app can't be used. |
| SoundCloud | A browser window of its own | Songs that need Go+ are left out on a free account. After an ad, you catch up with the session. |
| Cider (this fork) | The Cider desktop app | Uses Cider's local HTTP API (`http://127.0.0.1:10767`). Cider asks once for playback, queue and library access. Apple Music catalog IDs are shared with other Apple Music listeners. |
| Limusic (this fork) | The Limusic desktop app | Uses Limusic's device link. Pair once with the code Limusic shows under Devices. YouTube Music video IDs are shared with other YouTube Music listeners. |

The browser window uses Edge, Chrome, Brave, Brave Origin or Helium with a separate profile, so your normal
browser isn't touched. Sign in there once.


## Cider in this fork

This fork adds [Cider](https://cider.sh) as a music app. Attune talks to Cider's
official local API instead of injecting a script into the app:

- **Connect:** open Cider and click **Connect** on the Cider card. Cider shows a
  consent dialog for **playback**, **queue** and **library** access. The returned
  token is stored in `cider.json` in Attune's app-data folder (separate from
  `settings.json`, never sent to the UI or logs). If Cider rejects the token, Attune
  asks again.
- **Scopes:** `playback` (state, play/pause, seek, repeat, shuffle, autoplay),
  `queue` (read and edit the queue) and `library` (catalog search through
  `/api/v2/amapi/search`).
- **What works:** shared queue and playback control, queue edits (insert, remove,
  move), seeking, skip, repeat-one, autoplay setting, and Apple Music catalog
  lookup for songs queued from other services. Songs found on the Apple Music
  catalog are shared with other Apple Music listeners.
- **Limits:** Cider's own autoplay recommendations aren't exposed by the API, so
  Attune's autoplay stops after the last queued song. Shuffle is switched off
  during a session (as with the other apps) and left off afterwards; repeat is
  restored. Local/Cider state is polled every ~450 ms.
- **Updates:** this fork has no update feed; the official Attune updater is
  disabled in `tauri.conf.json` and `updates.rs` so official releases can't
  overwrite it.


## Limusic in this fork

This fork adds [Limusic](https://github.com/SimoHypers/limusic) as a music app.
Limusic has no local control API; Attune joins Limusic's own **device link** as a
remote device (the same link Limusic for Android uses) through Limusic's sync server.

- **Pair:** open Limusic, go to **Devices**, choose to show a pairing code, then enter
  the 6-letter code on the Limusic card in Attune and click **Pair**. Attune claims the
  link on `wss://sync.limusic.app/ws` and stores the link secret in `limusic.json` in
  Attune's app-data folder (never in `settings.json`, the UI or logs). After pairing,
  Connect uses the saved link.
- **What works:** reading the current song, playback position and queue; play/pause,
  seek, next/previous; queue insert, remove and move; repeat/autoplay settings; and
  YouTube Music catalog search (used to find songs queued from other services).
- **Limits:** Limusic's device link shares a queue window (20 played rows, the current
  song and up to 100 upcoming); longer upcoming queues are cut at 100. Removing the
  last song leaves Limusic paused on it. Limusic doesn't expose radio/autoplay
  recommendations through the link, so Attune's autoplay stops after the last queued
  song. Track matching uses YouTube Music's public search endpoint.

## What it does

- **Any mix of services.** Attune finds each song on everyone's own service. If yours
  doesn't have one, everyone sees that; if nobody listening can play it, it's skipped.
- **Shared control.** Anyone can change what's playing, or only the host if they turn
  off **Allow others to change what's playing**. The host can also remove someone, who
  then can't rejoin that session.
- **Stepping out.** Stop following for a while and resync later, without leaving.
- **Autoplay.** When the queue runs out, the host's music app picks what's next for
  everyone, if its autoplay is on.
- **Overlay.** A small note says who paused or skipped, even over a full-screen game.
  Clicks go through it, and you choose what it shows, when and where.
- **Discord.** Your status can show the song, with an optional **Listen along** button.
  Anyone who sees that button can join, so it's off until you turn it on.

**Limits:** up to 16 people per session. The music apps' own shuffle and repeat are off
during a session; Attune can repeat one song. How closely you're in step depends on
your connection and how fast each app loads a song.

## Privacy and security

- **What's shared:** the relay (the server that connects you) gets your name, a random
  ID for your installation, which music service you use, and the session's queue and
  playback. It passes them to the people in the session, keeps them in memory only and
  forgets them when the session ends. Its logs hold that random ID, but no names, songs
  or join codes.
- **Your music accounts** stay in the music apps. Attune never sees a password.
- **Join codes:** anyone with the code can join. The relay limits wrong guesses.
- **The debug port:** Attune controls a music app through Chromium's remote debugging
  port, which only programs on your own computer can reach. While the app runs with it,
  any of those programs could control the app and the account signed in there, as
  Attune does. It stays open until you close the music app, even if you quit Attune
  first.
- **Uninstalling** removes everything, including your settings and the sign-ins in
  Attune's own browser windows, unless you tick **Keep settings and sign-ins**. Logs you
  saved to Downloads stay.

Found a security problem? See [SECURITY.md](.github/SECURITY.md).

## If something goes wrong

- **The music app won't connect:** close it completely, tray icon included, and connect
  again from Attune.
- **You're out of step:** choose **Resync**.
- **It stopped working after a music app updated:** Attune relies on parts of these apps
  that aren't meant for others, so an update can break it. Check for a new version of
  Attune, then [open an issue](https://github.com/curlily/Attune/issues).

For a bug report, attach a log from Settings → **Advanced settings** → **Save log**. It
holds song titles, names and the join code, so look through it first.

## Run your own relay

The installed app uses a public relay. You can run your own instead; everyone in a
session has to use the same one. Set it in Settings → **Advanced settings** →
**Server address**.

Sessions live in the relay's memory, so restarting or updating it ends them.

### On your own computer or server

With [Rust](https://rustup.rs) installed:

```sh
git clone https://github.com/curlily/Attune.git
cd Attune
cargo run --release -p attune-server -- --bind 0.0.0.0:8787
```

Open port 8787 in your firewall. The server address is then `ws://<your address>:8787/ws`,
and `http://<your address>:8787/healthz` answers `ok`. Without `--bind`, only your own
computer can reach it.

`ws://` isn't encrypted. On the internet, put a reverse proxy with HTTPS in front and
use `wss://`. With [Caddy](https://caddyserver.com), for example, leave out `--bind` and
use this Caddyfile:

```
relay.example.com {
    reverse_proxy 127.0.0.1:8787
}
```

| Environment variable | Default | |
|---|---|---|
| `ATTUNE_BIND` | `127.0.0.1:8787` | Same as `--bind` |
| `ATTUNE_MAX_PARTICIPANTS` | `16` | People per session |
| `ATTUNE_RECONNECT_GRACE_SECS` | `60` | How long someone who loses connection keeps their place |
| `ATTUNE_JOIN_ATTEMPTS_PER_MINUTE` | `10` | Wrong codes per IP address |
| `ATTUNE_MAX_CONNECTIONS_PER_ADDRESS` | `50` | `0` turns off the flood limits per IP address |
| `ATTUNE_MAX_SESSION_MEMORY_MB` | `48` | Memory for all sessions, enough for several hundred. Each IP address gets a quarter |
| `RUST_LOG` | `info` | Log detail |

Behind a proxy everyone seems to have the proxy's address and shares its limits. Raise
`ATTUNE_JOIN_ATTEMPTS_PER_MINUTE` there, and if the proxy runs on another computer, set
`ATTUNE_MAX_CONNECTIONS_PER_ADDRESS` to `0`.

### On Cloudflare

The same relay runs as a Cloudflare Worker, which fits the free plan and brings its own
`wss://` address. You need [Node.js](https://nodejs.org), Rust and a Cloudflare account:

```sh
rustup target add wasm32-unknown-unknown
cd worker
npx wrangler@4 login
npx wrangler@4 deploy
```

It prints an address like `https://attune-relay.<you>.workers.dev`; in Attune, use
`wss://attune-relay.<you>.workers.dev/ws`. The settings above, except `ATTUNE_BIND` and
`RUST_LOG`, work as
[variables](https://developers.cloudflare.com/workers/configuration/environment-variables/)
in `worker/wrangler.toml`.

### Testing it

This creates a session with two clients, plays through a few changes and leaves:

```sh
cargo run -p attune-core --example remote_check -- wss://<address>/ws
```

## Build it yourself

You need Windows, [Node.js](https://nodejs.org) 22, stable [Rust](https://rustup.rs) and
[Tauri's prerequisites](https://tauri.app/start/prerequisites/) (the Microsoft C++ Build
Tools and WebView2).

```sh
git clone https://github.com/curlily/Attune.git
cd Attune
npm install
npx tauri build --no-sign
```

The installer ends up in `target/release/bundle/nsis/`. `--no-sign` skips signing the
update files, which needs Attune's private key.

Your build differs from the released one in one way: it connects to a relay on your own
computer (`ws://127.0.0.1:8787/ws`). Set another in Settings, or build one in by setting
`ATTUNE_DEFAULT_SERVER_URL` before you build.

It still offers Attune's official updates, which would replace it. If you publish a
version of your own, change the updater's `endpoints` and `pubkey` in
[`tauri.conf.json`](src-tauri/tauri.conf.json).

### Developing

```sh
cargo run -p attune-server   # a local relay, in a terminal of its own
npm run tauri dev
```

| Folder | What's in it |
|---|---|
| [`src/`](src/) | The app's interface (Svelte) |
| [`src-tauri/`](src-tauri/) | The desktop app: settings, tray, overlay, Discord, updates (Rust, Tauri) |
| [`core/`](core/) | Connects to the music apps and follows the session. Each app has an adapter in [`core/src/adapters/`](core/src/adapters/) |
| [`protocol/`](protocol/) | The messages between app and relay, and the rules of a session |
| [`relay/`](relay/) | The relay's logic, used by the two below |
| [`server/`](server/), [`worker/`](worker/) | The relay as a program of its own, and on Cloudflare |
| [`site/`](site/) | The download page |

Before sending a change, run what CI runs:

```sh
npm run build                # first: the Rust checks need the built page
npm run check
npm test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The tests use stand-ins for the music apps, so try changes to an adapter with the real
app too.

### Contributing

Bug reports and ideas are welcome as [issues](https://github.com/curlily/Attune/issues).
For anything bigger than a small fix, open one before you start, so we can talk it
through.

## License

Copyright (C) 2026 Lily. Attune is free software under the
[GNU Affero General Public License, version 3](LICENSE): you may use, change and share
it, and if you share a changed version or run one for others, you share its source too.
The software it's built with is listed under **Licences** in Settings.

Attune isn't affiliated with or endorsed by TIDAL, Spotify, YouTube, Apple or Discord.
Their names and logos belong to them.

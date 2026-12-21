# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

(The desktop app is a Svelte UI in a Tauri window on Windows; the download page is a static site.)

## Users

Small groups of friends who subscribe to different music services and listen together while gaming or chatting, often on Discord. Music is the background to what they're doing. Attune is usually in the tray or behind a full-screen game, and each person controls playback from their own music app.

Their job: hear the same song at the same moment as their friends, without anyone switching service.

## Product Purpose

Attune keeps everyone's own music app in step: play, pause, seeking, skips and queue edits made by one person are mirrored to everyone in the session.

Success means it disappears. Sessions stay in sync and nobody has to think about Attune.

## Positioning

Attune works across services (TIDAL, Spotify, YouTube Music, Apple Music) by following the music apps people already use. It is not a player: there is no library, no streaming and no account of its own.

## Operating Context

- **Getting in:** connect a music app, then create a session or join one with a four-letter code or an `attune://join/CODE` link. Discord's optional Listen along button leads to the download page with the code.
- **During a session:** people use their music app. Attune's tray icon shows the sync state, and the overlay names events over games ("Paused by Lily", "Stepped out: ad").
- **The window:** now playing, queue, listeners, step out or resync, leave. Freely resizable (360×560 by default, 360×440 at the least); the layout follows the window's size, and a session folds to a one-row tiny view on demand or when made shorter than 190 px. See DESIGN.md.
- **The site:** explains Attune, offers the Windows installer, and handles join links.

## Capabilities and Constraints

- Windows only. TIDAL and Spotify connect through their desktop apps; YouTube Music and Apple Music through a browser window of their own.
- Each person needs whatever their service requires to play full songs. Ads and previews make Attune step out of the session.
- Not every song exists on every service, so the UI must show who is missing what.
- Up to 16 people per session by default. One host, who can decide whether others may change playback and the queue.
- Sessions live in the relay's memory and end when it restarts.
- Attune doesn't change settings in people's music apps on its own, apart from shuffle and repeat, which stay off during a session and are restored.
- Songs are matched only through the services themselves and data shared in the session, never an outside lookup service.
- The installer isn't signed with a Windows certificate, so Windows may warn about it.
- The queue stays editable in Attune: reorder, play now, remove.
- Overlay: events show at once and are never delayed, grouped or summarised. It never takes focus, and clicks go through it.

**Terms:** session, join code, host, listening, step out, resync, catching up, in sync, out of sync, queue, autoplay, music app.

## Brand Commitments

- **Name:** Attune.
- **Personality:** playful and hobbyist, but clean and minimal. Never serious or corporate.
- **Mark:** the cat is the core idea. Chosen and built 2026-12-20: a "Round Tomcat", one solid cat head drawn by hand, master in `src/lib/cat.ts`. Round, wide head; medium ears (shorter than the head is tall) with soft, leaf-shaped inner ears; soft oval eyes set low and tilted toward the small cat mouth; no shine in the eyes. Young and soft, never a mask (at tray size it must not read as the Hollow Knight). One cat, not two. Everything else is rendered from the master by `scripts/render-icons.mjs`.
  - **States:** the window header shows the session's state as a looping animation, springy rather than linear: asleep, breathing, with Z's floating up (no session); smiling eyes, bobbing, an ear flicking (in sync); a set look, a soft squishy hop (catching up); shut eyes, ears tilted out, a lazy sway, an ear perking up (stepped out); squeezed > < eyes, ears back, a shudder now and then (out of sync). Without animation effects, the still face per state. The app icon and installer show the resting face (soft ovals); on the site the cat's face follows the conversation.
  - **Ears:** every ear shape is built from the same commands from the same base, so ears move by changing shape and never come off the head; inner ears always keep a rim.
  - **Tray:** the same drawing shrunk to each size (16, 20, 24, 32 px; not pixel art), picked by Windows' tray size, resting face; with a status mark the head shrinks into the upper right and the mark takes the lower left; dark version for light taskbars.
- **Voice:** short and plain. Labels name the thing or say what happened ("Autoplay", "Skipped by Lily"). No feature explanations, no "click to…" hints.
- **Promises:** no accounts, no tracking, free and open source (AGPL-3.0).
- Not affiliated with TIDAL, Spotify, YouTube or Apple; the site says so.

## Evidence on Hand

- The working app, its source and its releases on GitHub.
- Service logos in `src/assets/` and `site/assets/`; app icon in `site/assets/icon.png`.
- `LIVE_TESTS.md` records tests against the real music apps.
- The session picture on the site is drawn in HTML with invented songs and people; it is an illustration, not a screenshot.
- There are no testimonials, user numbers, press or benchmarks. Don't invent any.

## Product Principles

1. **Stay out of the way.** The music app is where people act; Attune earns attention only when something needs it.
2. **Say what happened, at once.** Name the person and the action in as few words as possible.
3. **Leave people's apps as they were.** Read and react rather than change settings.
4. **Ask for nothing.** No sign-up and no data the session doesn't need.
5. **Playful through character, not clutter.** Personality never costs clarity or space.

## Accessibility & Inclusion

Design target: WCAG 2.2 level AA, for the app, the overlay and the site, in light and dark and with every music app's Match colours. It is a target, not a compliance claim.

- Never show sync state, or any other state, by colour alone; pair it with a shape, icon or text.
- Keep what's there: reduced motion is respected, the queue can be reordered from the keyboard, and controls have labels.

# Design

The look chosen 2026-12-20 ("Apple, refined"): Apple Music's calm and type, a TIDAL-like top bar with the cat as the brand, and a layout that fits any window size without leaving room empty. Tokens live in `src/app.css`; this file says why they are what they are.

## Feel

Quiet, dark-first, and confident. The cover art brings the colour and the chrome stays neutral. Personality comes from the cat and a few springy moments, never from decoration. There is no glass, no gradients on surfaces (except the Start card), no eyebrow labels, and no grids of same-size cards as page structure.

## Window

- Frameless and freely resizable: 360×560 by default, at least 360×440. In a session it may go down to 96 px tall, which is the tiny view.
- Every screen is a size container (`container: page / size`) and sizes itself with `cqi` and `cqh`. The session goes from one column to two at **640 px wide**; Home at 520, the music app picker at 700.
- **360 px is the width everything is designed for first**: no screen asks for more, and moving between screens never widens the window. At 360×560 Home and the music app picker fit without scrolling. Below about 480 px of page height, Home puts Start in a single row and still fits at 360×440, while a session scrolls as one page.
- Resize handles sit on the right, bottom and corner edges. The top bar is the drag region.

## Top bar

52 px tall, with a blurred `--bar` fill, in this order:

1. The cat, which shows the session state and boops when clicked: a squash and a hop, ears tilting twice, a brief smile, and a note popping up.
2. On Settings, Overlay and Switch music app: Back and the page's name. Pages have no Back of their own; Esc does the same.
3. In a session: the join code chip, which copies the code, and Invite, which copies the link and is hidden below 560 px. A button that copies shows a tick on itself, with no message elsewhere.
4. A spacer.
5. On Home: the music app chip, which opens the app picker.
6. In a session: **Leave**, which is red and asks for a second click to confirm, then Settings.
7. Pin and minimize.

## Screens

- **Home:** "Listen together" over two cards, stacked when narrow and side by side from 520 px. The fourth letter joins, with no button; the card's title then says what joining is doing, so no room is kept for it. Join with a code sits on surface-1; Start a session is the only violet gradient card, the same in light and dark. Rejoin is a slim row under them.
- **Session (busy):** the cover in its own column, sized from the window's height (`min(100cqh − 290px, 38cqi)`) so the title, progress and Step out always fit under it. Next to it are Listening (cards, capped at 40% of the height, then scrolling) and Playing Next, which takes the remaining height and scrolls. When narrow, a 96 px cover sits beside the title and the timeline, and listeners become chips. Step out, repeat and autoplay share one row under the song at every size.
- **Session (quiet):** with nothing queued and at most two people, both columns are centred and the cover is larger, so nothing sits empty. When on your own, an invite card with the big code replaces the listeners.
- **Cover wash:** the current song's art, blurred by 70 px and faded towards the bottom, tints the top of the session screen (opacity 0.32 dark, 0.2 light).
- **Settings, Overlay:** a 560 px column centred in the window; the full width scrolls. Rows sit in groups (`.group`), one surface with hairlines between them, under a small title.
- **Connect, First run:** centred, with display headings. Each music app is one line: its logo, its name over its state, and what to do. In two columns when wide.

## Overlay

Small notifications in a corner, over games and other apps (`src/overlay/Overlay.svelte`).

- **A notification** is the app's card at a button's size: surface-1, a hairline, radius 11, 34 px tall, an icon and one line of Nunito. A song shows its cover, 5 px from three edges, and its artists in `--text-2`. Only warnings and errors tint the ring.
- **Its width comes from its contents**, by layout, never from a measurement.
- **Up to three stack**, the newest on top. Older ones step back (scale 0.94, then 0.88, and fainter) and stay lined up with the corner's edge. Each keeps its own time; a fourth pushes the oldest off.
- **Persistent mode's** song or state steps back behind an arriving notification and forward again after the last one.

## Colour

| Token | Dark | Light | Use |
|---|---|---|---|
| `--bg` | #141416 | #fbfbfd | window |
| `--surface-1/2/3` | #1c1c1f / #26262a / #313136 | #fff / #f1f1f5 / #e5e5ea | cards, fills, hover |
| `--text / -2 / -3` | #f5f5f7 / #a8a8ae / #8e8e94 | #1d1d1f / #5c5c62 / #6e6e73 | all ≥ 4.5:1 on `--bg` |
| `--accent` | #a194ff | #5a4ae0 | links, focus, active |
| `--accent-strong` | #6e5ff0 | #5f4fe6 | primary button fill |
| `--art` | #f08ab5 | #b2346c | the artist line only |

Sync states keep their colours but always come with an icon and words. Listener cards tint and ring only when something needs attention (catching up, out of sync).

## Type

Both fonts are bundled (`@fontsource-variable`, OFL), so nothing loads from the web.

- **Fredoka** (`--font-display`) is used for headings, section titles, the song title, buttons and join codes. Its round shapes echo the cat. `.display` is weight 600 at `clamp(24px, 4.4cqi, 44px)` with −0.01em tracking.
- **Nunito** (`--font`) is used for everything read: lists, settings, status. It is rounded like Fredoka but narrower and easier to read small. Body text is 14 px at weight 500.

## Shape and depth

- Radii: 8 for small, 11 for fields and buttons, 18 for cards; 12–16 for cover art.
- Buttons are 36 px tall with a soft fill and no border. Primary is `--accent-strong` with white text.
- Cards (`.card`) are surface-1 with a hairline ring and a soft shadow. Queue rows are 54 px tall, divided by hairlines that hide next to the hovered row. Their covers line up under the section's title; the hovered row's fill reaches 8 px past it, and its grip and bin appear over its end.

## People

Listeners have no avatars, since there are no accounts: each shows their music app's logo in that service's colour, their name, "you · host" tags, and their sync state.

## Motion

Short, and always with a cause: something moves because it was pressed, arrived, left or changed. The cat's loops are the only motion at rest. The pieces are in `src/lib/motion.ts`, `Swap.svelte`, `flight.ts` and `.arrive` in `app.css`.

| Curve | Use |
|---|---|
| `--ease-out` | answers to a press |
| `--ease-arrive` | something coming from nowhere |
| `--ease-travel` | something going from place to place, or opening its room |
| `--ease-spring` | small marks only: ticks, dots, typed letters, the cat |

- **Screens** crossfade quickly while their parts arrive in reading order, 45 ms apart: up from below going deeper, down from above going back. The top bar stays; what's in it opens and closes its own room (`squeeze`).
- **Labels change in place** (`Swap`): the old rolls out, the new rolls in, and the width eases, so a button is never replaced by another one.
- **Messages and rows open their own room** (`fold`), with the text showing once there's space for it. Nothing pushes its neighbours in one step.
- **A song change:** the next cover flies from its queue row to the big cover, the old one staying until it lands. Without a row in view, the covers crossfade.
- **Into the tiny view and back,** the cover travels between its two places while everything else fades, even as the window is still being dragged (`handoff.ts`).
- **Lists:** rows glide to new places (`flip` with `ListPlace`, which ignores the whole list having moved). A dragged row lifts, follows the pointer exactly, and settles when let go.
- **Paused**, the cover steps back a little. The progress bar glides only when someone seeks; otherwise it moves a pixel at a time.
- **The cat:** two copies of the boop animation alternate so that clicking during a boop restarts it.
- **Reduced motion** (Windows' animation effects off) turns movement into short fades or nothing, and shows the cat's still face.

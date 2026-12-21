# Rehearsal: the site's two demos

**Gold.** `CodeDemo` follows `window-row` (windows side by side, cut by the
stage) and `form-error` (typing into a field). `WayDemo` follows `hero-demo`.
The look, icons, cat and words are Attune's own (src/app.css, DESIGN.md).

**Beats.**
- `code` (about 9 s): Zoe types KWPZ, Attune joins, both windows show three
  listeners. Zoe leaves, which resets the loop.
- `way` (about 11 s): the window is dragged short until it is one row, over a game. "Paused by
  Lily" appears, then "Resumed by Lily". It opens again, which resets the loop.

**Captured.** On the real page (`/#how`, `/#way`) at 1200 and 390 wide, 18
frames each, plus a reduced-motion still of each at 1200.

**Gate.** Not passed. Every line about jumps, pops, swaps and hopping text was
fixed. These lines remain, and are left on purpose:
- *Clipped glyph, `.a-top > svg`*: the cat. Its svg has `overflow: visible`,
  and its Z's and ears are meant to move past the box. Nothing is cut.
- *Uneven gutters, `.dm-card`*: the join card is the first of two cards in a
  column. The gate measures it against the whole window.
- *Uneven gutters, `.attune`* (`way`): a small window in the corner of a game
  is what this demo shows.
- *Hard edge* and *clipped* (`way`): the window is being resized, so its edge
  crosses its content, as it does in the app.

**Film.** Inconclusive by its own measure: headless Edge dropped frames, so
motion inside those gaps wasn't judged.

**Not checked.** Firefox and Safari; a real phone.

Film it again: `npm i --no-save playwright-core`, copy Stageshow's
`scripts/*.mjs` into `node_modules/.film/`, serve `site/`, then
`node node_modules/.film/film.mjs "http://localhost:4173/#how" --select "#how .demo" --width 1200 --every 900 --count 18 --gate --out how.png`

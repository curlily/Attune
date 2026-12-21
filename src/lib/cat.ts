// The Attune cat: one round tomcat head, drawn on a 100 × 100 grid. This is
// the master for every copy of the logo. The app draws it through Logo.svelte;
// scripts/render-icons.mjs renders the app icons and tray pictures from it
// and writes it into the installer pages and the site.
//
// Plain TypeScript with no imports, so Node can run it as it is.

/** The cat's faces. The header shows the session's state with them; the
 *  icons use "rest". */
export type Pose = "rest" | "happy" | "hurry" | "relaxed" | "asleep" | "worried";

/** The part of the grid the head fills, ears included. */
export const BOX = { x: 6, y: 16, width: 88, height: 75 };

const SKULL = "M50 31C75 31 92 43 92 63C92 81 74 89 50 89C26 89 8 81 8 63C8 43 25 31 50 31Z";
const EAR =
  "M10 56C9 45 10.5 33 14 23C15.5 18.5 19.5 17.5 23 20C30 25.5 36.5 29.5 43 33L30 40Z";
/** The inner ear, cut out of the ear; rounded by a stroke. */
const INNER =
  "M20 29.5C24.5 31.5 29 33.5 32 35.5C28 37 24.5 39 21.8 41.5C20.2 37.5 19.6 33.5 20 29.5Z";
/** The ear laid back, flat out to the side: its own shape, grown from the
 *  same base, so it stays part of the head. */
const EAR_BACK =
  "M12 57C7 52 2.5 45 1 39C0.5 36 2.5 34 5.5 34.5C14 35.5 23 37 32 38.5L28 46Z";
const INNER_BACK =
  "M7 40C11 40.5 15.5 40.8 20 40.5C17.5 42.5 14.5 44.3 11.5 45.5C9.5 44 8 42.2 7 40Z";
/** Halfway between up and back: tilted out, half listening. */
const EAR_TILT =
  "M10 57C7 47 5 36 5.5 27C5.8 22.5 9 20.5 13 22.5C22 27 31 30 41 32L29 42Z";
const INNER_TILT =
  "M12 29C18 31.5 24 33.5 29.5 35C25.5 37 21.5 39.5 18 42C14.5 38 12.5 33.5 12 29Z";
const EARS: Partial<Record<Pose, [string, string]>> = {
  worried: [EAR_BACK, INNER_BACK],
  relaxed: [EAR_TILT, INNER_TILT],
};
/** Where an ear goes when it flicks: in sync it tips out, stepped out it
 *  perks up. Every ear shape is built from the same commands from the same
 *  base, so the animation can blend one into the other and it stays on the
 *  head. */
const FLICK: Partial<Record<Pose, [string, string]>> = {
  happy: [EAR_TILT, INNER_TILT],
  relaxed: [EAR, INNER],
};
const MOUTH = "M43 74q3.5 4 7 0q3.5 4 7 0";
/** A wavering line: uneasy. */
const MOUTH_WOBBLE = "M41 76q2.25 -3 4.5 0t4.5 0t4.5 0t4.5 0";
const EYE = { x: 19, y: 65 };

/** Mirror a path's x coordinates across the middle of the grid. */
function mirror(d: string): string {
  return d.replace(/(-?\d+(?:\.\d+)?) (-?\d+(?:\.\d+)?)/g, (_, x, y) => `${round(100 - Number(x))} ${y}`);
}

function round(n: number): number {
  return Math.round(n * 100) / 100;
}

/** The left eye at (x, y); `side` is 1 for the left eye, -1 for the right. */
function eye(pose: Pose, x: number, y: number, side: number): string {
  switch (pose) {
    case "rest":
      // Soft ovals, tilted toward the mouth.
      return `<ellipse cx="${x}" cy="${y}" rx="6.6" ry="8.8" transform="rotate(${-12 * side} ${x} ${y})"/>`;
    case "hurry": {
      // Lids slanting down toward the nose: set on catching up.
      const d =
        `M${x - 7.5 * side} ${y - 6}L${x + 7 * side} ${y - 1.5}` +
        `C${x + 8 * side} ${y + 4} ${x + 5 * side} ${y + 8.5} ${x} ${y + 8.5}` +
        `C${x - 5 * side} ${y + 8.5} ${x - 8 * side} ${y + 4} ${x - 7.5 * side} ${y - 6}Z`;
      return `<path d="${d}"/>`;
    }
    case "worried":
      // Squeezed shut, > <: troubled.
      return `<path d="M${x - 6 * side} ${y - 6}L${x + 5 * side} ${y}L${x - 6 * side} ${y + 6}" fill="none" stroke-width="5.5" stroke-linecap="round" stroke-linejoin="round"/>`;
    case "relaxed":
      // Shut, at ease: a level line.
      return `<path d="M${x - 8} ${y + 1}Q${x} ${y - 2} ${x + 8} ${y + 1}" fill="none" stroke-width="5.5" stroke-linecap="round"/>`;
    case "happy":
      // Closed in a smile.
      return `<path d="M${x - 8} ${y - 0.5}Q${x} ${y - 10.5} ${x + 8} ${y - 0.5}" fill="none" stroke-width="5.5" stroke-linecap="round"/>`;
    case "asleep":
      return `<path d="M${x - 8} ${y - 2}Q${x} ${y + 7} ${x + 8} ${y - 2}" fill="none" stroke-width="5.5" stroke-linecap="round"/>`;
  }
}

/** Z's beside the right ear while it sleeps, outside BOX: bold enough to
 *  read in the header, and low enough to stay clear of the window's top. */
const ZZZ =
  `<g fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round">` +
  `<path class="z1" d="M94 18h11l-11 12h11" stroke-width="5.5"/><path class="z2" d="M106 4h8l-8 9h8" stroke-width="4.5"/></g>`;

/**
 * The cat as SVG markup on the 100 × 100 grid, in `currentColor`, with its
 * face cut out (transparent). `id` names the mask and must be unique in the
 * page.
 *
 * Parts carry classes for Logo.svelte's animations: `cat` (the whole head),
 * `ear-l` and `ear-r` (each ear with its inner ear), `eyes`, and `z1`,
 * `z2` (the Z's).
 */
export function catMarkup(pose: Pose, id: string): string {
  const [ear, inner] = EARS[pose] ?? [EAR, INNER];
  const [flickEar, flickInner] = FLICK[pose] ?? [ear, inner];
  // Each ear carries its flicked shape for Logo.svelte's keyframes, and
  // the tilted one a boop (a click on the cat) flicks it to.
  const part = (side: "l" | "r", d: string, flicked: string, tilt: string) => {
    const [at, to, tip] = side === "l" ? [d, flicked, tilt] : [mirror(d), mirror(flicked), mirror(tilt)];
    return `<path class="ear-${side}" d="${at}" style="--ear:path('${at}');--flick:path('${to}');--tilt:path('${tip}')"/>`;
  };
  const cuts =
    `<g fill="#000" stroke="#000" stroke-width="3.5" stroke-linejoin="round">${part("l", inner, flickInner, INNER_TILT)}${part("r", inner, flickInner, INNER_TILT)}</g>` +
    `<g class="eyes" fill="#000" stroke="#000">${eye(pose, 50 - EYE.x, EYE.y, 1)}${eye(pose, 50 + EYE.x, EYE.y, -1)}</g>` +
    `<path d="${pose === "worried" ? MOUTH_WOBBLE : MOUTH}" fill="none" stroke="#000" stroke-width="3.4" stroke-linecap="round" stroke-linejoin="round"/>`;
  return (
    `<g class="cat"><mask id="${id}" maskUnits="userSpaceOnUse" x="-20" y="-20" width="140" height="140">` +
    `<rect x="-20" y="-20" width="140" height="140" fill="#fff"/>${cuts}</mask>` +
    `<g mask="url(#${id})" fill="currentColor"><path d="${SKULL}"/>${part("l", ear, flickEar, EAR_TILT)}${part("r", ear, flickEar, EAR_TILT)}</g></g>` +
    (pose === "asleep" ? ZZZ : "")
  );
}

/** A viewBox just around the head, square, with `margin` (a share of the
 *  side) on every edge. */
export function viewBox(margin = 0): string {
  const side = Math.max(BOX.width, BOX.height);
  const pad = (side * margin) / (1 - 2 * margin);
  const x = BOX.x - (side - BOX.width) / 2 - pad;
  const y = BOX.y - (side - BOX.height) / 2 - pad;
  return `${round(x)} ${round(y)} ${round(side + 2 * pad)} ${round(side + 2 * pad)}`;
}

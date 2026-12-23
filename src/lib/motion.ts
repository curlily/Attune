// Attune's motion, in one place. Svelte's transitions
// run as Web Animations, which the reduced-motion rule in app.css doesn't
// reach: with Windows' "Animation effects" off, movement here becomes a
// short fade or nothing.

import { prefersReducedMotion } from "svelte/motion";
import { flip as svelteFlip, type AnimationConfig } from "svelte/animate";
import { fade, fly as svelteFly, type FlyParams, type TransitionConfig } from "svelte/transition";

export { fade };

const REDUCED_FADE_MS = 120;

/** A CSS cubic-bezier() as an easing function. */
function bezier(x1: number, y1: number, x2: number, y2: number): (x: number) => number {
  const at = (a: number, b: number, t: number) =>
    3 * (1 - t) ** 2 * t * a + 3 * (1 - t) * t ** 2 * b + t ** 3;
  return (x) => {
    let low = 0;
    let high = 1;
    for (let i = 0; i < 20; i++) {
      const mid = (low + high) / 2;
      if (at(x1, x2, mid) < x) low = mid;
      else high = mid;
    }
    return at(y1, y2, (low + high) / 2);
  };
}

/** The two curves, the same as --ease-arrive and --ease-travel in app.css:
 *  something coming from nowhere, and something going from place to place. */
export const arrive = bezier(0.25, 0.8, 0.25, 1);
export const travel = bezier(0.45, 0, 0.1, 1);
export const TRAVEL_CSS = "cubic-bezier(0.45, 0, 0.1, 1)";

export function fly(node: Element, params?: FlyParams): TransitionConfig {
  if (prefersReducedMotion.current) return fade(node, { duration: REDUCED_FADE_MS });
  return svelteFly(node, { easing: arrive, ...params });
}

/** Contents trading places: the new in from below, the old out above and
 *  quicker, so the two barely overlap. */
export function roll(node: Element, { by = 7, quick = false, delay = 0 } = {}): TransitionConfig {
  return fly(node, { y: quick ? -by : by, delay, duration: quick ? 130 : 240 });
}

/** Text shows only once most of its room is there, so a moving edge never
 *  cuts through it. */
const late = (t: number) => Math.max(0, (t - 0.4) / 0.6);

/** Opens or closes the room something takes, along one axis. The gap of the
 *  flex box it's in opens with it, so nothing jumps at either end. */
function room(node: Element, axis: "x" | "y", duration: number): TransitionConfig {
  if (prefersReducedMotion.current) return { duration: 0 };
  const style = getComputedStyle(node);
  const parent = node.parentElement && getComputedStyle(node.parentElement);
  const along = axis === "x" ? "row" : "column";
  const px = (value: string) => parseFloat(value) || 0;
  const gap =
    parent?.display.includes("flex") && parent.flexDirection.startsWith(along)
      ? px(axis === "x" ? parent.columnGap : parent.rowGap)
      : 0;
  const [size, start, end] = axis === "x" ? ["width", "left", "right"] : ["height", "top", "bottom"];
  const full = px(style.getPropertyValue(size));
  const parts = [`padding-${start}`, `padding-${end}`, `border-${start}-width`, `border-${end}-width`, `margin-${start}`]
    .map((name) => [name, px(style.getPropertyValue(name))] as const);
  const margin = px(style.getPropertyValue(`margin-${end}`));
  // 0: still waiting for its own arrival (.arrive), which this takes over.
  const opacity = Number(style.opacity) || 1;
  return {
    duration,
    easing: travel,
    css: (t, u) =>
      `overflow: clip; flex: none; min-${size}: 0; ${size}: ${t * full}px; opacity: ${late(t) * opacity};` +
      `margin-${end}: ${t * margin - u * gap}px;` +
      parts.map(([name, value]) => `${name}: ${t * value}px;`).join(""),
  };
}

/** A row or message opening its room between others, and closing it. */
export function fold(node: Element, { duration = 260 } = {}): TransitionConfig {
  return room(node, "y", duration);
}

/** The same sideways, for the buttons of the top bar. */
export function squeeze(node: Element, { duration = 260 } = {}): TransitionConfig {
  return room(node, "x", duration);
}

/** Where a list was before its page changed, so its rows can tell a new place
 *  in the list from the whole list having moved. */
export class ListPlace {
  /** The list: `bind:this`. */
  el: HTMLElement | undefined;
  #before: DOMRect | undefined;

  /** Call in an `$effect.pre` that runs when the rows may change. */
  remember() {
    this.#before = this.el?.getBoundingClientRect();
  }

  get moved(): [number, number] {
    const now = this.el?.getBoundingClientRect();
    return now && this.#before ? [now.x - this.#before.x, now.y - this.#before.y] : [0, 0];
  }
}

/** Rows going to their new places in a list. What opens or closes above the
 *  list moves it already, and a row keeps its size: neither is animated. */
export function flip(
  node: Element,
  { from, to }: { from: DOMRect; to: DOMRect },
  { duration = 280, list }: { duration?: number; list: ListPlace },
): AnimationConfig {
  const [x, y] = list.moved;
  const start = new DOMRect(from.x + x, from.y + y, to.width, to.height);
  const still = Math.abs(start.x - to.x) < 1 && Math.abs(start.y - to.y) < 1;
  if (still || prefersReducedMotion.current) return { duration: 0 };
  return svelteFlip(node, { from: start, to }, { easing: travel, duration });
}

/** Eases an element's width, from what it was to what it was just given.
 *  Resolves when it's there. */
export async function easeWidth(node: Element, from: number, to: number) {
  if (prefersReducedMotion.current) return;
  // Also with nothing to ease: what goes with it takes as long.
  const easing = node.animate([{ width: `${from}px` }, { width: `${to}px` }], { duration: 280, easing: TRAVEL_CSS });
  await easing.finished.catch(() => {});
}

/** Moves an element from where it was to where it is now, keeping its shape. */
export function moveFrom(node: Element, from: DOMRect, scale = false) {
  if (prefersReducedMotion.current) return;
  const to = node.getBoundingClientRect();
  const by = scale && to.width ? from.width / to.width : 1;
  const [x, y] = [from.left - to.left, from.top - to.top];
  if (Math.abs(x) < 1 && Math.abs(y) < 1 && Math.abs(by - 1) < 0.005) return;
  node.animate(
    [
      { transformOrigin: "0 0", transform: `translate(${x}px, ${y}px) scale(${by})` },
      { transformOrigin: "0 0", transform: "none" },
    ],
    { duration: 480, easing: TRAVEL_CSS },
  );
}

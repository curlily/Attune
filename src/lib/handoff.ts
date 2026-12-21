// Between the full session and the tiny view: the cover travels from its
// place in one to its place in the other, and everything else fades. It runs
// while the window is still being resized, so what arrives moves relative to
// its own place, wherever the layout has put that by then.

import { prefersReducedMotion } from "svelte/motion";
import { TRAVEL_CSS } from "./motion";

const TRAVEL_MS = 340;
/** What fades in waits for what leaves (App.svelte's out:fade) to thin out. */
const FADE_IN = { duration: 200, delay: 70, fill: "backwards" as const };

const coverOf = (view: HTMLElement) => view.querySelector<HTMLElement>("[data-view-cover]");

function onScreen(box: DOMRect): boolean {
  return box.width > 0 && box.bottom > 0 && box.right > 0 && box.top < innerHeight && box.left < innerWidth;
}

/** Everything in the view but the cover, in as few elements as possible. */
function around(view: HTMLElement, cover: HTMLElement | null): Element[] {
  if (!cover) return [view];
  const rest: Element[] = [];
  for (let node: Element = cover; node !== view; node = node.parentElement!) {
    rest.push(...[...node.parentElement!.children].filter((sibling) => sibling !== node));
  }
  return rest;
}

/**
 * Call before the page changes views, with the one that leaves and the
 * window's size from before the resize that caused it. Returns the arrival,
 * to run on the new view once it's there.
 */
export function prepareHandoff(leaving: HTMLElement, [width, height]: [number, number]): (view: HTMLElement) => void {
  // It fades as it was, not squeezed into the new size.
  leaving.style.width = `${width}px`;
  leaving.style.height = `${height}px`;
  // Mid-journey this is where the cover is seen, so turning back is smooth.
  const old = coverOf(leaving);
  const from = old?.getBoundingClientRect();
  const radius = old ? parseFloat(getComputedStyle(old).borderRadius) || 0 : 0;

  return (view) => {
    // The same view again, if it hadn't finished leaving.
    view.style.width = view.style.height = "";
    const cover = coverOf(view);
    if (cover) cover.style.visibility = "";
    // This is the arrival; the screen's own (app.css's .arrive) is skipped.
    for (const animation of view.getAnimations({ subtree: true })) {
      if (animation instanceof CSSAnimation && animation.animationName === "arrive") animation.finish();
    }

    const travels = !!cover && !!old && !!from && onScreen(from) && !prefersReducedMotion.current;
    for (const element of around(view, travels ? cover : null)) element.animate([{ opacity: 0 }, {}], FADE_IN);
    if (!travels) return;

    old.style.visibility = "hidden";
    // Measured where it belongs, not where an earlier journey has it.
    cover.getAnimations().forEach((animation) => animation.id === "handoff" && animation.cancel());
    const to = cover.getBoundingClientRect();
    const scale = from.width / to.width;
    const x = from.left + from.width / 2 - (to.left + to.width / 2);
    const y = from.top + from.height / 2 - (to.top + to.height / 2);
    // translate and scale rather than transform, which a paused cover uses.
    const journey = cover.animate(
      [{ translate: `${x}px ${y}px`, scale: `${scale}`, borderRadius: `${radius / scale}px` }, {}],
      { duration: TRAVEL_MS, easing: TRAVEL_CSS, id: "handoff" },
    );
    // Nothing on the way clips it.
    view.classList.add("landing");
    const landed = () => {
      if (!cover.getAnimations().some((animation) => animation.id === "handoff")) view.classList.remove("landing");
    };
    journey.onfinish = journey.oncancel = landed;
  };
}

// The next song's cover flies from its row in the queue to the big cover,
// so a song change is seen as the row becoming what's playing.

import { prefersReducedMotion } from "svelte/motion";
import { TRAVEL_CSS } from "./motion";

export const FLIGHT_MS = 480;
/** The big cover, loaded meanwhile, takes over under the one that landed. */
const LAND_MS = 160;

/** The queue row's cover for this song, if it can be seen. */
function rowCover(entryId: string): { image: HTMLImageElement; box: DOMRect; radius: number } | null {
  const cover = document.querySelector<HTMLElement>(`[data-cover="${CSS.escape(entryId)}"]`);
  const image = cover?.querySelector("img");
  const list = cover?.closest(".scroll")?.getBoundingClientRect();
  if (!cover || !image?.complete || !image.naturalWidth || !list) return null;
  const box = cover.getBoundingClientRect();
  if (box.top < list.top - 1 || box.bottom > list.bottom + 1) return null;
  return { image, box, radius: parseFloat(getComputedStyle(cover).borderRadius) || 0 };
}

/**
 * Call before the page shows the new song. Returns the take-off, to run once
 * it does, or null when there's nothing to fly.
 */
export function prepareFlight(entryId: string): ((to: HTMLElement) => void) | null {
  if (prefersReducedMotion.current) return null;
  const from = rowCover(entryId);
  if (!from) return null;

  return (to) => {
    const end = to.getBoundingClientRect();
    if (!end.width) return;
    const scale = from.box.width / end.width;
    const flyer = from.image.cloneNode() as HTMLImageElement;
    flyer.removeAttribute("class");
    flyer.setAttribute("aria-hidden", "true");
    Object.assign(flyer.style, {
      position: "fixed",
      zIndex: "4",
      left: `${end.left}px`,
      top: `${end.top}px`,
      width: `${end.width}px`,
      height: `${end.height}px`,
      objectFit: "cover",
      transformOrigin: "0 0",
      pointerEvents: "none",
      borderRadius: getComputedStyle(to).borderRadius,
    });
    document.body.append(flyer);
    from.image.style.visibility = "hidden";
    const [x, y] = [from.box.left - end.left, from.box.top - end.top];
    const flight = flyer.animate(
      [
        { transform: `translate(${x}px, ${y}px) scale(${scale})`, borderRadius: `${from.radius / scale}px` },
        { transform: "none" },
      ],
      { duration: FLIGHT_MS, easing: TRAVEL_CSS },
    );
    const land = flyer.animate([{ opacity: 1 }, { opacity: 0 }], {
      delay: FLIGHT_MS + LAND_MS,
      duration: LAND_MS,
      fill: "forwards",
    });
    // Interrupted or done, it never stays behind.
    land.onfinish = land.oncancel = () => flyer.remove();
    flight.oncancel = () => flyer.remove();
  };
}

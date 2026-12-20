// Svelte's transitions, minding Windows' "Animation effects" setting. They
// run as Web Animations, which the reduced-motion rule in app.css doesn't
// reach: with effects off, movement becomes a short fade or nothing.

import { prefersReducedMotion } from "svelte/motion";
import { flip as svelteFlip, type AnimationConfig, type FlipParams } from "svelte/animate";
import {
  fade,
  fly as svelteFly,
  slide as svelteSlide,
  type FlyParams,
  type SlideParams,
  type TransitionConfig,
} from "svelte/transition";

export { fade };

const REDUCED_FADE_MS = 120;

export function fly(node: Element, params?: FlyParams): TransitionConfig {
  if (prefersReducedMotion.current) return fade(node, { duration: REDUCED_FADE_MS });
  return svelteFly(node, params);
}

export function slide(node: Element, params?: SlideParams): TransitionConfig {
  return svelteSlide(node, prefersReducedMotion.current ? { ...params, duration: 0 } : params);
}

export function flip(
  node: Element,
  fromTo: { from: DOMRect; to: DOMRect },
  params?: FlipParams,
): AnimationConfig {
  return svelteFlip(node, fromTo, prefersReducedMotion.current ? { ...params, duration: 0 } : params);
}

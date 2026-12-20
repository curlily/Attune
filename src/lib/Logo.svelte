<script lang="ts">
  // The Attune cat (see cat.ts, the master drawing). With `background`, the
  // app icon's dark rounded tile; without, the bare head in the text colour.
  // With `animated` it lives in a small loop for its pose (the header shows
  // the session's state so); with Windows' animation effects off it holds
  // the still pose.
  import { prefersReducedMotion } from "svelte/motion";
  import { catMarkup, viewBox, type Pose } from "./cat";

  let {
    size = 18,
    background = true,
    pose = "rest",
    animated = false,
  }: {
    size?: number;
    background?: boolean;
    pose?: Pose;
    animated?: boolean;
  } = $props();

  const id = $props.id();
  // The tile's side on the cat's grid, and its corner radius.
  const TILE_MARGIN = 0.14;
  let box = $derived(viewBox(background ? TILE_MARGIN : 0));
  let tile = $derived(box.split(" ").map(Number));
  let live = $derived(animated && !prefersReducedMotion.current);
</script>

<svg
  width={size}
  height={size}
  viewBox={box}
  class:live
  data-pose={pose}
  style:color={background ? "#fff" : undefined}
  aria-hidden="true"
  data-tauri-drag-region
>
  {#if background}
    <rect x={tile[0]} y={tile[1]} width={tile[2]} height={tile[3]} rx={tile[2] * 0.27} fill="#1a1b23" />
  {/if}
  {#key pose}
    <g class="pose">{@html catMarkup(pose, `cat-${id}`)}</g>
  {/key}
</svg>

<style>
  svg {
    flex: none;
    display: block;
    /* The Z's of the sleeping cat reach past the head. */
    overflow: visible;
  }

  /* Every loop starts and ends on the still pose, so nothing jumps when one
     begins or stops. Moves ease with a little overshoot, so they land
     springy rather than mechanical. Lengths are the drawing's units: the
     head is 88 wide, 22 px in the header, so 4 units make a pixel. */
  .live :global(:is(.pose, .cat, .z1, .z2)) {
    transform-box: view-box;
    transform-origin: 50px 89px;
  }

  /* A new face pops in. */
  .live :global(.pose) {
    animation: pop 420ms var(--ease-spring);
  }

  /* No session: breathing slowly, Z's floating up. */
  .live[data-pose="asleep"] :global(.cat) {
    animation: breathe 4.4s ease-in-out infinite;
  }
  .live[data-pose="asleep"] :global(:is(.z1, .z2)) {
    animation: float 3.2s ease-in-out infinite;
  }
  .live[data-pose="asleep"] :global(.z2) {
    animation-delay: 1.6s;
  }

  /* In sync: bobbing to the music, an ear flicking now and then. */
  .live[data-pose="happy"] :global(.cat) {
    animation: bob 2.4s infinite;
  }
  .live[data-pose="happy"] :global(.ear-r) {
    animation: flick 4.8s infinite;
  }

  /* Catching up: a soft, squishy hop. */
  .live[data-pose="hurry"] :global(.cat) {
    animation: hop 0.7s infinite;
  }

  /* Stepped out: a lazy sway, one ear perking up. */
  .live[data-pose="relaxed"] :global(.cat) {
    animation: lull 6s infinite;
  }
  .live[data-pose="relaxed"] :global(.ear-l) {
    animation: flick 5.2s 1.3s infinite;
  }

  /* Out of sync: a shudder that dies down, now and then. */
  .live[data-pose="worried"] :global(.cat) {
    animation: shudder 2.6s infinite;
  }

  @keyframes pop {
    from {
      transform: scale(0.84);
    }
  }
  @keyframes breathe {
    50% {
      transform: scale(1.04, 0.965);
    }
  }
  @keyframes float {
    0% {
      opacity: 0;
      transform: translate(-4px, 6px);
    }
    30% {
      opacity: 1;
      transform: translate(1px, 1px);
    }
    65% {
      opacity: 1;
      transform: translate(-2px, -4px);
    }
    100% {
      opacity: 0;
      transform: translate(4px, -10px);
    }
  }
  @keyframes bob {
    0%,
    50% {
      transform: none;
      animation-timing-function: cubic-bezier(0.45, 0, 0.3, 1.4);
    }
    25% {
      transform: rotate(-6deg);
      animation-timing-function: cubic-bezier(0.5, 0, 0.4, 1.25);
    }
    75% {
      transform: rotate(6deg);
      animation-timing-function: cubic-bezier(0.5, 0, 0.4, 1.25);
    }
  }
  /* Ears change shape rather than turn: each one blends into its flicked
     shape (cat.ts's --flick) and back, twice, the way a cat's ear twitches. */
  @keyframes flick {
    0%,
    84%,
    91%,
    98%,
    100% {
      d: var(--ear);
      animation-timing-function: cubic-bezier(0.3, 0, 0.2, 1);
    }
    87.5%,
    94.5% {
      d: var(--flick);
      animation-timing-function: cubic-bezier(0.4, 0, 0.3, 1.3);
    }
  }
  @keyframes hop {
    0%,
    100% {
      transform: none;
      animation-timing-function: cubic-bezier(0.4, 0, 0.6, 1);
    }
    18% {
      transform: scale(1.07, 0.92);
      animation-timing-function: cubic-bezier(0.3, 0, 0.3, 1);
    }
    50% {
      transform: translateY(-6px) scale(0.95, 1.06);
      animation-timing-function: cubic-bezier(0.5, 0, 0.7, 0.6);
    }
    78% {
      transform: scale(1.09, 0.9);
      animation-timing-function: cubic-bezier(0.3, 0, 0.3, 1.5);
    }
  }
  @keyframes lull {
    0%,
    100% {
      transform: none;
      animation-timing-function: cubic-bezier(0.45, 0, 0.35, 1.15);
    }
    50% {
      transform: rotate(-3.5deg);
      animation-timing-function: cubic-bezier(0.45, 0, 0.35, 1.15);
    }
  }
  @keyframes shudder {
    0%,
    58%,
    84%,
    100% {
      transform: none;
      animation-timing-function: ease-in-out;
    }
    62% {
      transform: rotate(-4deg) scale(0.98, 1.02);
      animation-timing-function: ease-in-out;
    }
    66.5% {
      transform: rotate(3.5deg);
      animation-timing-function: ease-in-out;
    }
    71% {
      transform: rotate(-2.4deg);
      animation-timing-function: ease-in-out;
    }
    75.5% {
      transform: rotate(1.4deg);
      animation-timing-function: ease-in-out;
    }
    80% {
      transform: rotate(-0.6deg);
      animation-timing-function: ease-in-out;
    }
  }
</style>

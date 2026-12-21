<script lang="ts">
  // The Attune cat (see cat.ts, the master drawing). With `background`, the
  // app icon's dark rounded tile; without, the bare head in the text colour.
  // With `animated` it lives in a small loop for its pose (the header shows
  // the session's state so); with Windows' animation effects off it holds
  // the still pose.
  import { untrack } from "svelte";
  import { prefersReducedMotion } from "svelte/motion";
  import { catMarkup, viewBox, type Pose } from "./cat";

  let {
    size = 18,
    background = true,
    pose = "rest",
    animated = false,
    boop = 0,
    drag = true,
  }: {
    size?: number;
    background?: boolean;
    pose?: Pose;
    animated?: boolean;
    /** Bump it to play the boop: a squash, a hop, ears flicking, a smile. */
    boop?: number;
    /** Dragging it moves the window (not when it's a button). */
    drag?: boolean;
  } = $props();

  const id = $props.id();
  // The tile's side on the cat's grid, and its corner radius.
  const TILE_MARGIN = 0.14;
  let box = $derived(viewBox(background ? TILE_MARGIN : 0));
  let tile = $derived(box.split(" ").map(Number));
  let live = $derived(animated && !prefersReducedMotion.current);

  // Two names for the same boop, swapped each time, so a click during one
  // starts it over. It clears when done, letting the pose's loop go on.
  const BOOP_MS = 900;
  let booping = $state<"a" | "b" | null>(null);
  let lastBoop = 0;
  $effect(() => {
    if (boop === lastBoop) return;
    lastBoop = boop;
    if (prefersReducedMotion.current) return;
    // Untracked: setting it mustn't re-run this and cancel the timer.
    booping = untrack(() => booping) === "a" ? "b" : "a";
    const timer = setTimeout(() => (booping = null), BOOP_MS);
    return () => clearTimeout(timer);
  });

  // The smile moves in the pose's own loop, at the same point in it: a
  // still head swapped for a breathing one would jump by a pixel.
  let svg = $state<SVGSVGElement>();
  $effect(() => {
    if (!booping) return;
    const loop = (head: string) => svg?.querySelector(`${head} .cat`)?.getAnimations()[0];
    const [face, smile] = [loop(".pose"), loop(".smile")];
    if (face && smile) smile.currentTime = face.currentTime;
  });

  // The endless loops are drawn at 30 frames a second, not at the screen's
  // rate: every frame repaints the whole masked drawing, which on a 170 Hz
  // screen kept a quarter of a core busy for as long as the cat was shown.
  // So they're held, and moved on by a timer. Read afresh each time, as a new
  // pose or a boop starts new ones. The short one-off moves (a pop, a boop)
  // still run at full rate.
  const FRAME_MS = 1000 / 30;
  $effect(() => {
    if (!live || !svg) return;
    const cat = svg;
    let last = performance.now();
    const timer = setInterval(() => {
      const now = performance.now();
      const passed = now - last;
      last = now;
      // All read before any is changed: reading one after changing another
      // makes the browser work out the styles again each time.
      const loops = cat
        .getAnimations({ subtree: true })
        .filter((animation) => animation.effect?.getTiming().iterations === Infinity)
        .map((loop) => ({ loop, held: loop.playState === "paused", at: Number(loop.currentTime ?? 0) }));
      for (const { loop, held, at } of loops) {
        if (!held) loop.pause();
        loop.currentTime = at + passed;
      }
    }, FRAME_MS);
    return () => clearInterval(timer);
  });
</script>

<svg
  bind:this={svg}
  width={size}
  height={size}
  viewBox={box}
  class:live
  class:boop-a={booping === "a"}
  class:boop-b={booping === "b"}
  data-pose={pose}
  style:color={background ? "#fff" : undefined}
  aria-hidden="true"
  data-tauri-drag-region={drag ? "" : undefined}
>
  {#if background}
    <rect x={tile[0]} y={tile[1]} width={tile[2]} height={tile[3]} rx={tile[2] * 0.27} fill="#1a1b23" />
  {/if}
  <!-- The boop hops this whole group, so the pose's own loop carries on
       inside it and nothing snaps when a boop starts or ends. -->
  <g class="hopper">
    <g class="face">
      {#key pose}
        <g class="pose">{@html catMarkup(pose, `cat-${id}`)}</g>
      {/key}
    </g>
    <!-- The smile a boop shows in place of any other face. -->
    {#if booping && pose !== "happy"}
      <g class="smile">{@html catMarkup("happy", `smile-${id}`)}</g>
    {/if}
  </g>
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
  svg :global(:is(.hopper, .pose, .smile, .cat)) {
    transform-box: view-box;
    transform-origin: 50px 89px;
  }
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

  /* The boop. Listed after the loops so it wins while it plays. The faces
     swap at once, at the deepest squash, where the motion hides the cut: a
     fade would show two half-clear heads (and two sets of ears) at once. */
  .boop-a .hopper {
    animation: boop-hop-a 900ms;
  }
  .boop-b .hopper {
    animation: boop-hop-b 900ms;
  }
  .boop-a :global(:is(.ear-l, .ear-r)) {
    animation: boop-ears-a 900ms;
  }
  .boop-b :global(:is(.ear-l, .ear-r)) {
    animation: boop-ears-b 900ms;
  }
  .boop-a:not([data-pose="happy"]) .face {
    animation: boop-hide-a 900ms both;
  }
  .boop-b:not([data-pose="happy"]) .face {
    animation: boop-hide-b 900ms both;
  }
  .boop-a :global(.smile) {
    animation: boop-show-a 900ms both;
  }
  .boop-b :global(.smile) {
    animation: boop-show-b 900ms both;
  }
  @keyframes boop-hop-a {
    0%,
    100% {
      transform: none;
    }
    12% {
      transform: scale(1.12, 0.86);
      animation-timing-function: cubic-bezier(0.3, 0, 0.3, 1);
    }
    34% {
      transform: translateY(-18px) scale(0.94, 1.08) rotate(-5deg);
      animation-timing-function: cubic-bezier(0.5, 0, 0.7, 0.6);
    }
    52% {
      transform: scale(1.08, 0.92);
      animation-timing-function: cubic-bezier(0.3, 0, 0.3, 1.5);
    }
    68% {
      transform: scale(0.98, 1.03) rotate(2deg);
    }
    84% {
      transform: rotate(-1deg);
    }
  }
  @keyframes boop-hop-b {
    0%,
    100% {
      transform: none;
    }
    12% {
      transform: scale(1.12, 0.86);
      animation-timing-function: cubic-bezier(0.3, 0, 0.3, 1);
    }
    34% {
      transform: translateY(-18px) scale(0.94, 1.08) rotate(-5deg);
      animation-timing-function: cubic-bezier(0.5, 0, 0.7, 0.6);
    }
    52% {
      transform: scale(1.08, 0.92);
      animation-timing-function: cubic-bezier(0.3, 0, 0.3, 1.5);
    }
    68% {
      transform: scale(0.98, 1.03) rotate(2deg);
    }
    84% {
      transform: rotate(-1deg);
    }
  }
  @keyframes boop-ears-a {
    0%,
    14%,
    50%,
    100% {
      d: var(--ear);
    }
    30%,
    64% {
      d: var(--tilt);
    }
  }
  @keyframes boop-ears-b {
    0%,
    14%,
    50%,
    100% {
      d: var(--ear);
    }
    30%,
    64% {
      d: var(--tilt);
    }
  }
  @keyframes boop-hide-a {
    0%,
    84%,
    100% {
      opacity: 1;
      animation-timing-function: step-end;
    }
    14% {
      opacity: 0;
      animation-timing-function: step-end;
    }
  }
  @keyframes boop-hide-b {
    0%,
    84%,
    100% {
      opacity: 1;
      animation-timing-function: step-end;
    }
    14% {
      opacity: 0;
      animation-timing-function: step-end;
    }
  }
  @keyframes boop-show-a {
    0%,
    84%,
    100% {
      opacity: 0;
      animation-timing-function: step-end;
    }
    14% {
      opacity: 1;
      animation-timing-function: step-end;
    }
  }
  @keyframes boop-show-b {
    0%,
    84%,
    100% {
      opacity: 0;
      animation-timing-function: step-end;
    }
    14% {
      opacity: 1;
      animation-timing-function: step-end;
    }
  }
</style>

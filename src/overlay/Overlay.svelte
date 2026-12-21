<script lang="ts">
  // The overlay window's page: small notifications, drawn over other apps
  // and games. The window is click-through and never focused; Rust places
  // it in the chosen corner and shows or hides it.
  //
  // Two layers: flashes (something just happened), and the rest (persistent
  // mode only: an ongoing state, or what's playing), which shows when no
  // flash is up. Flashes that come close together stack, the newest on top
  // at full size and the older ones stepping back. Each keeps its own time;
  // one too many pushes the oldest off. Nothing waits for an animation.
  //
  // Every notification is as wide as its contents, by layout alone.
  import { onMount } from "svelte";
  import { fade } from "svelte/transition";
  import { prefersReducedMotion } from "svelte/motion";
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import Icon, { type IconName } from "../lib/Icon.svelte";
  import Swap from "../lib/Swap.svelte";
  import type { ProviderId } from "../lib/api";
  import { arrive } from "../lib/motion";
  import { applyTheme, savedTheme, systemMode, watchSystemMode, type Mode } from "../lib/theme";

  type Corner = "topLeft" | "topRight" | "bottomLeft" | "bottomRight";
  interface Note {
    icon: IconName;
    text: string;
    /** Quieter, after the text (a song's artists). */
    detail?: string;
    tone: "info" | "success" | "warning" | "danger";
    /** Album art in place of the icon (a new song). */
    cover?: string;
  }
  interface Flash extends Note {
    durationMs: number;
    corner: Corner;
  }
  interface Rest {
    rest: Note | null;
    /** Shown faded: the song, with "dim" on. */
    dim: boolean;
    corner: Corner;
  }

  /** At once (`MAX_FLASHES` in notify/overlay.rs). */
  const MAX = 3;
  const HEIGHT = 34;
  const GAP = 6;
  /** Room for the shadows (part of the window's size in notify/screen.rs). */
  const EDGE = 14;
  /** Newest first: each one further back is smaller and fainter. */
  const DEPTH = [
    { scale: 1, opacity: 1 },
    { scale: 0.94, opacity: 0.86 },
    { scale: 0.88, opacity: 0.7 },
  ];

  /** Newest first. */
  let flashes = $state<(Flash & { id: number })[]>([]);
  let nextId = 0;
  let rest = $state<Rest>({ rest: null, dim: false, corner: "bottomRight" });
  let corner = $state<Corner>("bottomRight");
  const timers = new Set<ReturnType<typeof setTimeout>>();
  // Covers that didn't load: the icon shows instead.
  let brokenCover = $state<string | null>(null);
  // Looks like the main window: Attune's colours, or with the Match theme
  // the music app's. The choice lives in localStorage, which this page
  // shares with the main window (and hears changes to).
  let theme = $state(savedTheme());
  let provider = $state<ProviderId | null>(null);
  let mode = $state<Mode>(systemMode());
  $effect(() => applyTheme(theme, provider, mode));

  function show(flash: Flash) {
    const id = nextId++;
    corner = flash.corner;
    flashes = [{ ...flash, id }, ...flashes].slice(0, MAX);
    const timer = setTimeout(() => {
      timers.delete(timer);
      flashes = flashes.filter((other) => other.id !== id);
    }, flash.durationMs);
    timers.add(timer);
  }

  onMount(() => {
    const unwatch = watchSystemMode((next) => (mode = next));
    const onStorage = () => (theme = savedTheme());
    window.addEventListener("storage", onStorage);
    const stops = [
      listen<Flash>("overlay-flash", (event) => show(event.payload)),
      listen<Rest>("overlay-rest", (event) => {
        rest = event.payload;
        corner = rest.corner;
      }),
      listen<ProviderId | null>("provider-changed", (event) => (provider = event.payload)),
    ];
    Promise.all(stops)
      .then(() => invoke<ProviderId | null>("overlay_ready"))
      .then((connected) => (provider = connected));
    return () => {
      unwatch();
      window.removeEventListener("storage", onStorage);
      stops.forEach((stop) => stop.then((unlisten) => unlisten()));
      timers.forEach(clearTimeout);
    };
  });

  let right = $derived(corner.endsWith("Right"));
  let bottom = $derived(corner.startsWith("bottom"));

  /** How far from the screen's edge the `index`th sits. The newest is always
   *  the topmost: in a bottom corner it lands on the older ones, in a top
   *  corner it moves them down. */
  function offset(index: number): number {
    const nearer = bottom ? DEPTH.slice(index + 1, flashes.length) : DEPTH.slice(0, index);
    const distance = nearer.reduce((sum, { scale }) => sum + HEIGHT * scale + GAP, 0);
    return bottom ? -distance : distance;
  }

  /** Arrives from just above, whole and readable almost at once. */
  function enter(node: Element) {
    if (prefersReducedMotion.current) return fade(node, { duration: 120 });
    return {
      duration: 320,
      easing: arrive,
      css: (t: number, u: number) =>
        `opacity: ${Math.min(1, t * 2)}; transform: translateY(${-10 * u}px) scale(${1 - 0.04 * u})`,
    };
  }

  /** Leaves by stepping back once more: down and off, or up to the screen's
   *  edge when it's the last one in a top corner. Rust hides the window
   *  after this (`FADE_MS` in notify/overlay.rs). */
  function leave(node: Element) {
    if (prefersReducedMotion.current) return fade(node, { duration: 120 });
    const by = bottom || flashes.length ? 8 : -8;
    return {
      duration: 180,
      easing: arrive,
      css: (t: number, u: number) =>
        `opacity: ${t}; transform: translateY(${by * u}px) scale(${1 - 0.06 * u})`,
    };
  }

  /** The rest steps back behind an arriving flash, and forward after it. */
  function behind(node: Element) {
    if (prefersReducedMotion.current) return fade(node, { duration: 120 });
    return {
      duration: 220,
      easing: arrive,
      css: (t: number, u: number) => `opacity: ${t}; transform: scale(${1 - 0.08 * u})`,
    };
  }
</script>

{#snippet face(note: Note)}
  <span class="face">
    {#if note.cover && note.cover !== brokenCover}
      <img class="cover" src={note.cover} alt="" onerror={() => (brokenCover = note.cover ?? null)} />
    {:else}
      <span class="glyph {note.tone}" class:busy={note.icon === "refresh"}>
        <Icon name={note.icon} size={16} />
      </span>
    {/if}
    <span class="text">{note.text}</span>
    {#if note.detail}<span class="detail">{note.detail}</span>{/if}
  </span>
{/snippet}

<div class="stage" class:right class:bottom style:--edge="{EDGE}px" style:--height="{HEIGHT}px">
  {#if rest.rest && !flashes.length}
    <div class="place">
      <div class="note {rest.rest.tone}" class:dim={rest.dim} transition:behind>
        <Swap value={`${rest.rest.icon} ${rest.rest.text} ${rest.rest.detail}`}>
          {@render face(rest.rest)}
        </Swap>
      </div>
    </div>
  {/if}

  {#each flashes as flash, index (flash.id)}
    <div
      class="place"
      style:z-index={MAX - index}
      style:opacity={DEPTH[index].opacity}
      style:transform="translateY({offset(index)}px) scale({DEPTH[index].scale})"
    >
      <div class="note {flash.tone}" in:enter out:leave>{@render face(flash)}</div>
    </div>
  {/each}
</div>

<style>
  :global(html),
  :global(body.overlay) {
    background: transparent;
  }

  .stage {
    position: relative;
    height: 100%;
  }

  /* Where a notification sits: pinned to the corner, so whatever its width
     or depth, its outer edge lines up with the others'. */
  .place {
    position: absolute;
    top: var(--edge);
    left: var(--edge);
    max-width: calc(100% - 2 * var(--edge));
    transform-origin: top left;
    transition:
      transform 320ms var(--ease-arrive),
      opacity 320ms var(--ease-arrive);
  }
  .right .place {
    right: var(--edge);
    left: auto;
    transform-origin: top right;
  }
  .bottom .place {
    top: auto;
    bottom: var(--edge);
    transform-origin: bottom left;
  }
  .bottom.right .place {
    transform-origin: bottom right;
  }

  /* The app's card at a button's size: the same surface, hairline and
     corners. The shadow stays inside the window's edge. */
  .note {
    display: flex;
    align-items: center;
    width: max-content;
    max-width: 100%;
    height: var(--height);
    overflow: clip;
    border-radius: var(--radius);
    background: var(--surface-1);
    box-shadow:
      0 0 0 1px var(--ring, var(--border-strong)),
      0 1px 2px rgb(0 0 0 / 0.2),
      0 3px 10px rgb(0 0 0 / 0.22);
    color: var(--text);
    font-size: 13px;
    font-weight: 650;
    line-height: 18px;
    transform-origin: inherit;
    transition:
      background 260ms,
      box-shadow 260ms;
  }
  /* Ringed only when something needs attention, as listeners are. */
  .note.warning {
    --ring: color-mix(in oklab, var(--warning) 45%, var(--surface-1));
  }
  .note.danger {
    --ring: color-mix(in oklab, var(--danger) 50%, var(--surface-1));
  }
  /* The song, while nothing else is up: there, but out of the way. Only the
     surface fades, not the text, which has to read over any game. */
  .note.dim {
    background: color-mix(in oklab, var(--surface-1) 75%, transparent);
    box-shadow: none;
  }
  .dim .glyph,
  .dim .detail {
    color: inherit;
  }

  /* While the rest's width eases, its contents hold to the pinned edge and
     the far edge does the moving. */
  .right .note :global(.swap) {
    justify-content: end;
  }
  .right .note :global(.swap > .face) {
    justify-self: end;
  }

  .face {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    /* The widest a notification gets: the window without its edges. */
    max-width: 344px;
    padding: 0 13px 0 10px;
    white-space: nowrap;
  }
  .text,
  .detail {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  /* A long title gives way to the artists, which take only so much. */
  .detail {
    flex: none;
    max-width: 130px;
    color: var(--text-2);
    font-weight: 500;
  }

  .glyph {
    display: grid;
    flex: none;
    /* Icons are drawn inside an empty border of their own. */
    margin: 0 -2px;
    color: var(--accent);
    animation: pop 340ms var(--ease-spring);
  }
  .glyph.busy {
    color: var(--busy);
  }
  .glyph.success {
    color: var(--success);
  }
  .glyph.warning {
    color: var(--warning);
  }
  .glyph.danger {
    color: var(--danger);
  }
  /* The same distance from three sides, its corners following the card's. */
  .cover {
    flex: none;
    width: 24px;
    height: 24px;
    margin-left: -5px;
    border-radius: 6px;
    object-fit: cover;
    animation: pop 340ms var(--ease-arrive);
  }

  @keyframes pop {
    from {
      opacity: 0;
      transform: scale(0.6);
    }
  }
</style>

<script lang="ts">
  import { tick, untrack } from "svelte";
  import { ListPlace, flip, fly } from "./motion";
  import { api, errorText, type QueueItem, type RuntimeStatus } from "./api";
  import { app } from "./app.svelte";
  import Cover from "./Cover.svelte";
  import Icon from "./Icon.svelte";
  import Marquee from "./Marquee.svelte";
  import Section from "./Section.svelte";

  let { status }: { status: RuntimeStatus } = $props();

  /** Row height in px; dragging maps pointer movement to positions with it. */
  const ROW = 54;
  /** Longer queues show this many and a count of the rest. */
  const SHOWN = 150;

  /** Dragging this close to the edge of what's in view scrolls the list,
   *  faster the closer it gets (px, px per second). */
  const EDGE = 48;
  const EDGE_SPEED = 900;

  /** How long a change made here may take to show in the session. */
  const CONFIRM_MS = 3000;

  // The upcoming songs as shown. Follows the session, except while dragging
  // and while a change made here is on its way: until the session's status
  // shows it. The server answers before that status arrives, and showing
  // the older one in between brought a removed row back for a moment.
  let order = $state<QueueItem[]>(untrack(() => status.queue.slice(1)));
  /** A change made here, and a test for the session's queue having it. */
  interface Change {
    done: (queue: QueueItem[]) => boolean;
  }
  // Each waits on its own: with one slot, the first of two quick removals
  // ended the wait for both, and the second row came back for a moment.
  let changes = $state.raw<Change[]>([]);
  $effect(() => {
    const queue = status.queue;
    const waiting = changes.filter((change) => !change.done(queue));
    if (waiting.length !== changes.length) changes = waiting;
    if (waiting.length === 0 && !drag) order = queue.slice(1);
  });

  /** Make a change here, then show the session again once it has it. */
  async function change(call: () => Promise<void>, done: Change["done"]) {
    const entry: Change = { done };
    const forget = () => (changes = changes.filter((other) => other !== entry));
    changes = [...changes, entry];
    try {
      await call();
      setTimeout(forget, CONFIRM_MS);
    } catch (error) {
      forget();
      app.toast(errorText(error), "error");
    }
  }

  let warnings = $derived(new Map(status.warnings.map((w) => [w.entryId, w])));

  interface Drag {
    entryId: string;
    from: number;
    startY: number;
    pointerY: number;
    /** Where on the list it was picked up, from the list's top. */
    grabbedAt: number;
    dy: number;
  }
  let drag = $state<Drag | null>(null);
  /** Just let go of: it glides into its place, on top until it's there. */
  let settling = $state<string | null>(null);
  /** The row under the pointer: its long title pans. */
  let hovered = $state<string | null>(null);

  let visibleItems = $derived(order.slice(0, SHOWN));
  const list = new ListPlace();
  $effect.pre(() => {
    void [visibleItems, status];
    list.remember();
  });

  // The window follows the pointer, not the grip: reordering moves the
  // row's element, which loses pointer capture, and a quick drag left the
  // grip behind and stopped getting moves.
  function startDrag(event: PointerEvent, item: QueueItem) {
    if (event.button !== 0 || !app.canControl || !list.el) return;
    event.preventDefault();
    const from = order.findIndex((entry) => entry.entryId === item.entryId);
    const y = event.clientY;
    drag = { entryId: item.entryId, from, startY: y, pointerY: y, grabbedAt: y - listTop(), dy: 0 };
    scroller = findScroller(list.el);
    window.addEventListener("pointermove", moveDrag);
    window.addEventListener("pointerup", endDrag);
    window.addEventListener("pointercancel", endDrag);
    window.addEventListener("wheel", wheelDrag, { passive: false });
    // Scroll events don't bubble; capturing sees them from any box.
    window.addEventListener("scroll", follow, true);
    edgeAt = undefined;
    edgeFrame = requestAnimationFrame(scrollAtEdge);
  }

  function stopListening() {
    window.removeEventListener("pointermove", moveDrag);
    window.removeEventListener("pointerup", endDrag);
    window.removeEventListener("pointercancel", endDrag);
    window.removeEventListener("wheel", wheelDrag);
    window.removeEventListener("scroll", follow, true);
    cancelAnimationFrame(edgeFrame);
  }
  $effect(() => stopListening);

  function moveDrag(event: PointerEvent) {
    if (!drag) return;
    drag.pointerY = event.clientY;
    follow();
  }

  const listTop = () => list.el?.getBoundingClientRect().top ?? 0;

  /** Put the dragged row under the pointer, wherever the list has scrolled.
   *  It stays within the list: past the end it would make the list longer,
   *  and scrolling to the end would never get there. */
  function follow() {
    if (!drag) return;
    const dy = drag.pointerY - listTop() - drag.grabbedAt;
    drag.dy = Math.max(-drag.from * ROW, Math.min((clamp(Infinity) - drag.from) * ROW, dy));
    const target = clamp(drag.from + Math.round(drag.dy / ROW));
    const current = order.findIndex((entry) => entry.entryId === drag!.entryId);
    if (target !== current) order = reorder(order, current, target);
  }

  /** What scrolls the list: its section, or the whole page in a short window. */
  let scroller: HTMLElement | null = null;
  function findScroller(from: HTMLElement): HTMLElement | null {
    for (let el = from.parentElement; el; el = el.parentElement) {
      // A lifted last row reaches a pixel past its box: that's no scrolling.
      if (el.scrollHeight > el.clientHeight + 1 && /auto|scroll/.test(getComputedStyle(el).overflowY)) return el;
    }
    return null;
  }

  /** The wheel scrolls the list even with the pointer dragged off it. */
  function wheelDrag(event: WheelEvent) {
    if (!scroller || event.ctrlKey || scroller.contains(event.target as Node)) return;
    event.preventDefault();
    scroller.scrollBy({ top: event.deltaY });
  }

  let edgeFrame = 0;
  let edgeAt: number | undefined;
  /** Scrolling still owed: less than a pixel would be rounded away. */
  let edgeRest = 0;
  function scrollAtEdge(now: number) {
    edgeFrame = requestAnimationFrame(scrollAtEdge);
    const seconds = Math.min(now - (edgeAt ?? now), 50) / 1000;
    edgeAt = now;
    if (!drag || !scroller) return;
    const speed = edgeSpeed(drag, scroller.getBoundingClientRect());
    edgeRest = speed === 0 ? 0 : edgeRest + speed * seconds;
    const by = Math.trunc(edgeRest);
    if (by === 0) return;
    edgeRest -= by;
    scroller.scrollTop += by;
    follow();
  }

  /** Only towards the edge it was dragged to: picking up the last row in
   *  view doesn't scroll by itself. */
  function edgeSpeed({ pointerY, startY }: Drag, { top, bottom }: DOMRect): number {
    const above = top + EDGE - pointerY;
    const below = pointerY - (bottom - EDGE);
    const eased = (depth: number) => Math.min(depth / EDGE, 1) ** 2 * EDGE_SPEED;
    if (above > 0 && pointerY < startY) return -eased(above);
    if (below > 0 && pointerY > startY) return eased(below);
    return 0;
  }

  async function endDrag() {
    stopListening();
    if (!drag) return;
    const { entryId, from } = drag;
    const to = order.findIndex((entry) => entry.entryId === entryId);
    drag = null;
    settling = entryId;
    setTimeout(() => settling === entryId && (settling = null), 240);
    if (to !== from) await commitMove(entryId, to);
  }

  function clamp(index: number): number {
    return Math.max(0, Math.min(Math.min(order.length, SHOWN) - 1, index));
  }

  function reorder(list: QueueItem[], from: number, to: number): QueueItem[] {
    const next = [...list];
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);
    return next;
  }

  /** `to` counts upcoming songs; the session counts the current song as 0. */
  async function commitMove(entryId: string, to: number) {
    await change(
      () => api.queueMove(entryId, to + 1),
      (queue) => queue.findIndex((entry) => entry.entryId === entryId) === to + 1,
    );
  }

  /** The song "Play now" was pressed on, until it's asked for. */
  let starting = $state<string | null>(null);

  async function playNow(item: QueueItem) {
    // Its row stays until the song starts, and its cover flies from there.
    starting = item.entryId;
    await change(
      () => api.queuePlayNow(item.entryId),
      (queue) => queue[0]?.entryId === item.entryId,
    );
    if (starting === item.entryId) starting = null;
  }

  async function remove(item: QueueItem) {
    order = order.filter((entry) => entry.entryId !== item.entryId);
    await change(
      () => api.queueRemove(item.entryId),
      (queue) => !queue.some((entry) => entry.entryId === item.entryId),
    );
  }

  /** What a keyboard move did, for screen readers. */
  let moved = $state("");

  /** Moving a row's element drops its focus: give it back to the grip. */
  async function keepFocus(entryId: string) {
    await tick();
    if (document.activeElement === document.body) document.getElementById(`grip-${entryId}`)?.focus();
  }

  /** Keyboard reordering on the grip: arrow keys move by one. */
  async function onGripKey(event: KeyboardEvent, item: QueueItem) {
    if (!app.canControl) return;
    const from = order.findIndex((entry) => entry.entryId === item.entryId);
    const to = event.key === "ArrowUp" ? from - 1 : event.key === "ArrowDown" ? from + 1 : from;
    if (to === from || to < 0 || to >= order.length) return;
    event.preventDefault();
    order = reorder(order, from, to);
    moved = `${item.track.title}, ${to + 1} of ${order.length}`;
    await keepFocus(item.entryId);
    await commitMove(item.entryId, to);
    await keepFocus(item.entryId);
  }

  function offset(item: QueueItem): number {
    if (drag?.entryId !== item.entryId) return 0;
    const current = order.findIndex((entry) => entry.entryId === item.entryId);
    return drag.dy - (current - drag.from) * ROW;
  }
</script>

<Section title="Playing Next" count={order.length || undefined} locked={app.canControl ? null : "Host controls"}>
  <p class="sr-only" aria-live="polite">{moved}</p>
  {#if order.length === 0}
    <p class="empty muted" in:fly={{ y: 6, duration: 300 }}><Icon name="music" size={14} /> Nothing up next</p>
  {/if}
  <ol bind:this={list.el} class:sorting={drag !== null} style:--row="{ROW}px">
    {#each visibleItems as item (item.entryId)}
      {@const warning = warnings.get(item.entryId)}
      <li
        class:dragging={drag?.entryId === item.entryId}
        class:settling={settling === item.entryId}
        class:starting={starting === item.entryId}
        class:editable={app.canControl}
        onpointerenter={() => (hovered = item.entryId)}
        onpointerleave={() => (hovered = null)}
        style:transform="translateY({offset(item)}px)"
        animate:flip={{ list, duration: drag?.entryId === item.entryId ? 0 : 260 }}
        in:fly={{ y: 10, duration: 320 }}
        out:fly={{ x: -14, duration: 150 }}
      >
        {#if app.canControl}
        <!-- Only the cover plays: the song changes for everyone, so a stray
             click on the row mustn't. -->
        <button
          class="cover"
          data-cover={item.entryId}
          title="Play now"
          aria-label="Play {item.track.title} now"
          onclick={() => playNow(item)}
        >
          <Cover url={item.track.coverUrl} lazy size={40} />
          <span class="play-mark"><Icon name="play" size={14} /></span>
        </button>
        {:else}
        <span class="cover" data-cover={item.entryId}><Cover url={item.track.coverUrl} lazy size={40} /></span>
        {/if}
        <span class="song">
          <Marquee class="title" active={hovered === item.entryId && !drag}>{item.track.title}</Marquee>
          <span class="artist">
            {#if !item.playableHere}
              <span class="missing"><Icon name="alert" size={12} /> Not on {app.providerName} for you</span>
            {:else if warning}
              <span class="missing"><Icon name="alert" size={12} /> {warning.missingFor.join(", ")} can't play this</span>
            {:else}
              {item.track.artists.join(", ")}
            {/if}
            {#if item.addedBy}<span class="added">· added by {item.addedBy}</span>{/if}
          </span>
        </span>
        {#if app.canControl}
          <span class="tools">
            <button
              id="grip-{item.entryId}"
              class="icon-btn grip"
              title="Drag to reorder"
              aria-label="Move {item.track.title}. Use the arrow keys to move it."
              onpointerdown={(event) => startDrag(event, item)}
              onkeydown={(event) => onGripKey(event, item)}
            >
              <Icon name="grip" size={14} />
            </button>
            <button class="icon-btn remove" title="Remove from the queue" onclick={() => remove(item)}>
              <Icon name="trash" size={14} label="Remove {item.track.title}" />
            </button>
          </span>
        {/if}
      </li>
    {/each}
  </ol>
  {#if order.length > SHOWN}
    <p class="more muted">and {order.length - SHOWN} more</p>
  {/if}
</Section>

<style>
  ol {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  /* The browser would scroll along with a row that changes places. */
  ol.sorting {
    overflow-anchor: none;
  }

  /* The cover sits under the section's title; the row's fill reaches past
     it on both sides (Section leaves that room). */
  li {
    position: relative;
    display: flex;
    align-items: center;
    gap: 12px;
    height: var(--row);
    margin-inline: -8px;
    padding-inline: 8px;
    border-radius: 12px;
    background: transparent;
    transition:
      background var(--fast),
      box-shadow var(--base),
      scale var(--base) var(--ease-out);
  }
  li.settling {
    z-index: 1;
    transition:
      background var(--fast),
      box-shadow var(--base),
      scale var(--base) var(--ease-out),
      transform 220ms var(--ease-arrive);
  }
  li:hover {
    background: var(--surface-2);
  }
  /* A hairline between songs, hidden next to the one pointed at. */
  li + li::before {
    content: "";
    position: absolute;
    top: 0;
    left: 60px;
    right: 8px;
    height: 1px;
    background: var(--border);
    transition: opacity var(--fast);
  }
  li:hover::before,
  li:hover + li::before,
  li.dragging::before,
  li.dragging + li::before {
    opacity: 0;
  }
  /* Picked up: it lifts, and follows the pointer exactly. */
  li.dragging {
    z-index: 2;
    background: var(--surface-3);
    box-shadow: 0 10px 26px rgb(0 0 0 / 0.38);
    scale: 1.02;
    transition:
      background var(--fast),
      box-shadow var(--base),
      scale var(--base) var(--ease-out);
  }

  /* Over the end of the row while it's pointed at, which gives them room. */
  .tools {
    position: absolute;
    right: 6px;
    display: flex;
    opacity: 0;
    transform: translateX(4px);
    pointer-events: none;
    transition:
      opacity var(--fast),
      transform var(--base) var(--ease-arrive);
  }
  li:hover .tools,
  li.dragging .tools,
  li:has(:focus-visible) .tools {
    opacity: 1;
    transform: none;
    pointer-events: auto;
  }
  li.editable:is(:hover, .dragging, :has(:focus-visible)) .song {
    padding-right: 62px;
  }
  .grip {
    cursor: grab;
    touch-action: none;
  }
  li.dragging .grip {
    cursor: grabbing;
  }

  .play-mark {
    position: absolute;
    inset: 0;
    z-index: 1;
    display: grid;
    place-items: center;
    background: rgb(0 0 0 / 0.5);
    color: #fff;
    opacity: 0;
    transition: opacity var(--fast);
  }
  li:hover .play-mark,
  li.starting .play-mark,
  .cover:focus-visible .play-mark {
    opacity: 1;
  }
  /* Takes no room until the row is pointed at or focused. */
  .added {
    display: none;
  }
  li:hover .added,
  li:focus-within .added {
    display: inline;
    animation: appear var(--base);
  }
  @keyframes appear {
    from {
      opacity: 0;
    }
  }

  .cover {
    position: relative;
    display: grid;
    place-items: center;
    flex: none;
    width: 42px;
    height: 42px;
    padding: 0;
    overflow: hidden;
    border: 0;
    border-radius: 8px;
    background: var(--surface-2);
    color: var(--text-3);
  }
  .cover :global(img) {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  .song {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
    line-height: 1.35;
  }
  .song span {
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .song :global(.title) {
    font-weight: 600;
  }
  .artist {
    color: var(--text-2);
    font-size: 12px;
  }
  .missing {
    color: var(--warning);
  }
  .missing :global(svg) {
    display: inline;
    vertical-align: -1.5px;
  }

  .remove:hover {
    color: var(--danger);
  }

  .empty {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 2px 0 0;
  }
  .more {
    margin: 4px 0 0;
    font-size: 12px;
  }
</style>

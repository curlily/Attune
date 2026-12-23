<script lang="ts">
  import type { Snippet } from "svelte";
  import { roll } from "./motion";

  // A label that changes in place: when `value` changes, the old contents
  // roll out as the new roll in, and the width eases between the two, so
  // what's beside it moves along instead of jumping. `end`: it's pinned at
  // its right edge and grows from there, the new contents coming once most of
  // their room is open.
  const LATE_MS = 60;
  let { value, end = false, children }: { value: unknown; end?: boolean; children: Snippet } = $props();

  let width = $state<number | null>(null);
  let newest: HTMLElement | undefined;

  // The observer's size is the laid-out one, whatever scales the button.
  function measure(node: HTMLElement) {
    newest = node;
    const observer = new ResizeObserver(([entry]) => {
      if (node === newest) width = entry.borderBoxSize[0].inlineSize;
    });
    observer.observe(node);
    return { destroy: () => observer.disconnect() };
  }
</script>

<span class="swap" class:end style:width={width === null ? null : `${width}px`}>
  {#key value}
    <span class="face" use:measure in:roll={{ delay: end ? LATE_MS : 0 }} out:roll={{ quick: true }}>{@render children()}</span>
  {/key}
</span>

<style>
  .swap {
    display: inline-grid;
    align-items: center;
    gap: inherit;
    overflow: clip;
    overflow-clip-margin: 4px;
    white-space: nowrap;
    transition: width var(--move) var(--ease-travel);
  }
  .face {
    grid-area: 1 / 1;
    justify-self: start;
    display: inline-flex;
    align-items: center;
    gap: inherit;
    width: max-content;
  }
  .end {
    justify-content: end;
  }
</style>

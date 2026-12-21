<script lang="ts">
  import type { Snippet } from "svelte";
  import { roll } from "./motion";

  // A label that changes in place: when `value` changes, the old contents
  // roll out as the new roll in, and the width eases between the two, so
  // what's beside it moves along instead of jumping.
  let { value, children }: { value: unknown; children: Snippet } = $props();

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

<span class="swap" style:width={width === null ? null : `${width}px`}>
  {#key value}
    <span class="face" use:measure in:roll out:roll={{ quick: true }}>{@render children()}</span>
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
</style>

<script lang="ts">
  import type { Snippet } from "svelte";
  import { fadeOverflow } from "./actions";
  import { slide } from "./motion";
  import { app, type SectionId } from "./app.svelte";
  import { collapse } from "./collapse";
  import Icon from "./Icon.svelte";

  // A titled part of the session view, below a divider. It can be folded to
  // its title (remembered), and leaves altogether, animated, when the window
  // gets too short for it (`shown`). Its content scrolls on its own when it
  // doesn't fit, fading out at the bottom while there's more below and at
  // the top once it's scrolled.
  let {
    id,
    title,
    count,
    shown = true,
    grow = false,
    maxHeight,
    locked,
    children,
  }: {
    id: SectionId;
    title: string;
    count?: number;
    shown?: boolean;
    /** Take the room that's left in the column. */
    grow?: boolean;
    maxHeight?: string;
    /** Why its songs or people can't be changed: shown next to the title. */
    locked?: string | null;
    children: Snippet;
  } = $props();

  let collapsed = $derived(app.collapsed[id]);
</script>

{#if shown}
<section class:grow={grow && !collapsed} style:max-height={maxHeight} transition:collapse>
  <h2>
    <button class="head" aria-expanded={!collapsed} onclick={() => app.toggleSection(id)}>
      <span class="section-title">
        {title}{count !== undefined ? ` · ${count}` : ""}
        {#if locked}<span class="locked"><Icon name="lock" size={12} /> {locked}</span>{/if}
      </span>
      <span class="chevron" class:collapsed><Icon name="chevron" size={14} /></span>
    </button>
  </h2>
  {#if !collapsed}
    <div class="content scroll" use:fadeOverflow transition:slide={{ duration: 180 }}>
      {@render children()}
    </div>
  {/if}
</section>
{/if}

<style>
  section {
    display: flex;
    flex-direction: column;
    flex: none;
    min-height: 0;
    /* The divider above it. */
    margin-top: 14px;
    padding-top: 12px;
    border-top: 1px solid var(--border);
  }
  section.grow {
    flex: 1 1 0;
  }

  h2 {
    margin: 0;
    font-size: inherit;
  }
  .head .section-title {
    display: flex;
    align-items: center;
  }
  .locked {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    margin-left: 6px;
    font-weight: 400;
  }

  .head {
    display: flex;
    align-items: center;
    gap: 4px;
    width: 100%;
    min-height: 24px;
    margin: 0 0 2px;
    padding: 2px 0;
    border: 0;
    background: none;
    color: var(--text-3);
    text-align: left;
    transition: color var(--fast);
  }
  .head:hover {
    color: var(--text-2);
  }
  .head .section-title {
    flex: 1;
    margin: 0;
    color: inherit;
  }
  .chevron {
    display: grid;
    transition: transform var(--base) var(--ease-out);
  }
  .chevron.collapsed {
    transform: rotate(-90deg);
  }

  .content {
    min-height: 0;
    flex: 0 1 auto;
  }
  /* Its edges clip: rings go inside. */
  .content :global(:focus-visible) {
    outline-offset: -2px;
  }
</style>

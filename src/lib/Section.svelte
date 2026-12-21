<script lang="ts">
  import type { Snippet } from "svelte";
  import { fadeOverflow } from "./actions";
  import Icon from "./Icon.svelte";

  // A titled part of the session view. Its content scrolls on its own when
  // it doesn't fit, fading out at the bottom while there's more below and
  // at the top once it's scrolled.
  let {
    title,
    count,
    locked,
    children,
  }: {
    title: string;
    count?: number;
    /** Why its songs or people can't be changed: shown next to the title. */
    locked?: string | null;
    children: Snippet;
  } = $props();
</script>

<section>
  <h2>
    {title}
    {#if count !== undefined}<span class="count">{count}</span>{/if}
    {#if locked}<span class="locked"><Icon name="lock" size={12} /> {locked}</span>{/if}
  </h2>
  <div class="content scroll" use:fadeOverflow>
    {@render children()}
  </div>
</section>

<style>
  section {
    display: flex;
    flex-direction: column;
    min-height: 0;
  }

  h2 {
    display: flex;
    align-items: baseline;
    gap: 8px;
    margin: 0 0 6px;
    font-size: clamp(15px, 1.6cqi, 18px);
    font-weight: 600;
  }
  .count {
    color: var(--text-3);
    font-size: 13px;
    font-weight: 500;
  }
  .locked {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    color: var(--text-3);
    font-size: 12px;
    font-weight: 500;
  }

  /* Wider than its title by the rows' own inset, so covers and chips line
     up under it while a hovered row's fill reaches past them. */
  .content {
    min-height: 0;
    flex: 0 1 auto;
    margin-inline: -8px;
    padding-inline: 8px;
  }
  /* Its edges clip: rings go inside. */
  .content :global(:focus-visible) {
    outline-offset: -2px;
  }
</style>

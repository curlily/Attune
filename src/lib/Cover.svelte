<script module lang="ts">
  import { SvelteSet } from "svelte/reactivity";

  // Art that couldn't be loaded (gone, blocked, offline): not asked for
  // again while Attune runs.
  const failed = new SvelteSet<string>();
</script>

<script lang="ts">
  import { fade } from "svelte/transition";
  import { coverAt } from "./coverSize";
  import Icon from "./Icon.svelte";

  let {
    url,
    iconSize = 14,
    lazy = false,
    animate = false,
    hold = () => 0,
    size,
  }: {
    url: string | null | undefined;
    iconSize?: number;
    lazy?: boolean;
    animate?: boolean;
    /** How long the old one stays before the new one shows, in ms. */
    hold?: () => number;
    /** Widest it is drawn, in CSS px: asks the image server for that size. */
    size?: number;
  } = $props();

  // Sized for the screen's pixels (but not re-asked on every resize); the
  // URL as shared if the sized one can't be had.
  let sized = $derived(url && size ? coverAt(url, size * Math.max(window.devicePixelRatio, 1)) : url);
  let shown = $derived([sized, url].find((candidate) => candidate && !failed.has(candidate)) ?? null);
</script>

<!-- The note stays underneath: it shows while the image loads and when
     there is none. The parent sizes the box and positions the image. -->
<Icon name="music" size={iconSize} />
{#if shown}
  {#key shown}
    <img
      src={shown}
      alt=""
      loading={lazy ? "lazy" : "eager"}
      draggable="false"
      onerror={() => failed.add(shown)}
      in:fade={{ duration: animate ? 320 : 0, delay: hold() && hold() - 160 }}
      out:fade={{ duration: animate ? 320 : 0, delay: hold() }}
    />
  {/key}
{/if}

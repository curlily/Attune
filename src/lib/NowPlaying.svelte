<script lang="ts">
  import { tick, type Snippet } from "svelte";
  import { fade, fold, roll } from "./motion";
  import { FLIGHT_MS, prepareFlight } from "./flight";
  import type { RuntimeStatus } from "./api";
  import { app } from "./app.svelte";
  import { currentCover, livePosition } from "./current.svelte";
  import Cover from "./Cover.svelte";
  import Icon from "./Icon.svelte";
  import Marquee from "./Marquee.svelte";
  import Swap from "./Swap.svelte";
  import { api, errorText } from "./api";
  import { formatTime, ownBadge, ownHint, showsOwnBadge } from "./status";

  let {
    status,
    action,
  }: {
    status: RuntimeStatus;
    /** The session's main button, at the head of the controls. */
    action: Snippet;
  } = $props();

  let current = $derived(status.queue[0]);
  let badge = $derived(ownBadge(status.sync, status.behindMs));
  let hint = $derived(ownHint(status.sync, app.interruption, app.providerName));
  let warning = $derived(status.warnings.find((w) => w.songsAhead === 0));
  const cover = currentCover(() => status);
  const playback = livePosition(() => status);

  // A song coming up from the queue brings its cover along: the old one
  // stays until it lands.
  let art = $state<HTMLElement>();
  let landing = 0;
  let playing: string | undefined;
  $effect.pre(() => {
    const id = current?.entryId;
    if (id === playing) return;
    const takeOff = id && playing ? prepareFlight(id) : null;
    playing = id;
    landing = takeOff ? FLIGHT_MS : 0;
    if (takeOff) void tick().then(() => art && takeOff(art));
  });

  let repeating = $derived(status.repeat === "one");
  async function toggleRepeat() {
    try {
      await api.setRepeat(repeating ? "off" : "one");
    } catch (error) {
      app.toast(errorText(error), "error");
    }
  }

  // The music app's own autoplay, switched there as its own button would.
  // Only the host's adds songs, so only the host sees it.
  async function toggleAutoplay() {
    try {
      await api.setAutoplay(!status.autoplay);
    } catch (error) {
      app.toast(errorText(error), "error");
    }
  }

  let skipping = $state(false);
  async function skip() {
    if (!current) return;
    skipping = true;
    try {
      await api.queueRemove(current.entryId);
    } catch (error) {
      app.toast(errorText(error), "error");
    } finally {
      skipping = false;
    }
  }
</script>

<section class="now">
  <div class="art" data-view-cover class:paused={current && !status.playback.isPlaying} bind:this={art}>
    <Cover url={cover.url} iconSize={28} animate size={460} hold={() => landing} />
    {#if current && !status.playback.isPlaying}
      <span class="paused-mark" transition:fade={{ duration: 160 }}><Icon name="pause" size={24} label="Paused" /></span>
    {/if}
  </div>
  <div class="meta">
    {#key current?.entryId}
      <div class="song" in:roll out:roll={{ quick: true }}>
        {#if current}
          <p class="title"><Marquee>{current.track.title}</Marquee></p>
          <p class="artist"><Marquee>{current.track.artists.join(", ")}</Marquee></p>
        {:else}
          <p class="title">Nothing queued</p>
        {/if}
      </div>
    {/key}
  </div>
  {#if current}
    <div class="timeline" class:paused={!status.playback.isPlaying}>
      <span class="time">{formatTime(playback.position)}</span>
      <div class="progress" aria-hidden="true" use:playback.bar>
        <div class="bar" class:jumping={playback.jumping} style:transform="scaleX({playback.fraction})"></div>
      </div>
      <span class="time">{playback.duration ? formatTime(playback.duration) : "–:––"}</span>
    </div>
  {/if}
</section>

<!-- Being in sync shows next to "you" in the listeners; this space is for
     anything else. -->
<div class="announce" role="status">
{#if showsOwnBadge(status)}
  <div class="opening" transition:fold>
    <div class="badge {badge.tone}">
      <Swap value={badge.text}>
        {#if badge.busy}<span class="spinner"></span>{:else}<Icon name={badge.icon} size={14} />{/if}
        <span>{badge.text}</span>
      </Swap>
      {#if hint}<span class="hint" transition:fold>{hint}</span>{/if}
    </div>
  </div>
{/if}
</div>

{#if warning && warning.missingFor.length}
  <div class="opening" transition:fold>
    <p class="warning">
      <Icon name="alert" size={13} />
      <span class="who">{warning.missingFor.join(", ")} can't play this song</span>
      {#if !app.autoRemove && app.canControl}
        <button
          class="skip"
          onclick={skip}
          aria-busy={skipping}
          disabled={skipping}
        >
          <Icon name="skip" size={12} /> Skip
        </button>
      {/if}
    </p>
  </div>
{/if}

<!-- Guests who can't change repeat see it only while it's on. -->
<div class="controls">
  {@render action()}
  {#if current && (app.canControl || repeating)}
    <button
      class="icon-btn toggle repeat"
      aria-pressed={repeating}
      disabled={!app.canControl}
      title={app.lockedReason ?? "Repeat"}
      onclick={toggleRepeat}
    >
      <Icon name="repeat" size={16} label="Repeat" />
      <span class="one" class:on={repeating} aria-hidden="true">1</span>
    </button>
  {/if}
  {#if current && app.autoplayCounts}
    <button class="icon-btn toggle" aria-pressed={status.autoplay} title="Autoplay" onclick={toggleAutoplay}>
      <Icon name="autoplay" size={16} label="Autoplay" />
    </button>
  {/if}
</div>

<style>
  /* Laid out in the session view's column: never squeezed by the lists. */
  .now,
  .announce,
  .opening,
  .controls {
    flex: none;
  }

  /* Narrow: a small cover, with the title and the timeline beside it. Wide
     (the session view puts this in its own column): the cover across the
     column, the rest below. */
  .now {
    display: grid;
    grid-template-columns: 96px minmax(0, 1fr);
    grid-template-rows: 1fr auto;
    column-gap: 16px;
    row-gap: 8px;
  }

  .art {
    position: relative;
    grid-row: 1 / -1;
    display: grid;
    place-items: center;
    width: 100%;
    aspect-ratio: 1;
    overflow: hidden;
    border-radius: 14px;
    background: var(--surface-2);
    color: var(--text-3);
    box-shadow: 0 14px 34px rgb(0 0 0 / 0.22);
    transition:
      transform 420ms var(--ease-travel),
      box-shadow 420ms var(--ease-travel);
  }
  /* Paused: the cover steps back. */
  .art.paused {
    transform: scale(0.95);
    box-shadow: 0 6px 16px rgb(0 0 0 / 0.18);
  }
  .art :global(img) {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  @container page (min-width: 640px) {
    .now {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: none;
      row-gap: 14px;
    }
    .art {
      grid-row: auto;
      margin-bottom: 4px;
      border-radius: 18px;
    }
    .title {
      font-size: clamp(18px, 2.1cqi, 25px);
    }
  }

  .paused-mark {
    position: absolute;
    inset: 0;
    z-index: 1;
    display: grid;
    place-items: center;
    background: rgb(0 0 0 / 0.55);
    color: #fff;
    backdrop-filter: blur(5px);
  }

  .meta {
    min-width: 0;
    display: grid;
    align-items: end;
  }
  .song {
    grid-area: 1 / 1;
    min-width: 0;
    line-height: 1.3;
  }
  .song p {
    margin: 0;
  }
  .artist {
    margin-top: 2px;
    color: var(--art);
    font-weight: 500;
  }

  .controls {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 14px;
  }
  .toggle {
    flex: none;
    width: 36px;
    height: 36px;
    border-radius: var(--radius);
    color: var(--text-3);
  }
  .toggle[aria-pressed="true"] {
    color: var(--accent);
  }
  .toggle:disabled {
    cursor: default;
  }
  /* "1": the one song repeats. It says it's on, so no dot. */
  .repeat::after {
    content: none;
  }
  .one {
    position: absolute;
    right: 5px;
    bottom: 4px;
    font-size: 8.5px;
    font-weight: 700;
    line-height: 1;
    opacity: 0;
    transform: scale(0.4);
    transition:
      opacity var(--fast),
      transform var(--base) var(--ease-spring);
  }
  .one.on {
    opacity: 1;
    transform: none;
  }
  .title {
    font-family: var(--font-display);
    font-size: 17px;
    font-weight: 600;
  }

  .timeline {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--text-3);
    font-size: 11.5px;
    font-variant-numeric: tabular-nums;
  }
  .time {
    flex: none;
    min-width: 28px;
  }
  .time:last-child {
    text-align: right;
  }
  .progress {
    flex: 1;
    height: 5px;
    overflow: hidden;
    border-radius: 3px;
    background: var(--surface-3);
  }
  /* Full width, scaled from the left: a scale is drawn at fractions of a
     pixel, a width snaps to whole ones (the bar stepped about once a
     second), and it needs no layout per frame. The track's own rounded,
     clipping edge shapes it. */
  .bar {
    height: 100%;
    background: var(--text);
    transform-origin: left;
    will-change: transform;
    transition: background var(--base);
  }
  /* Only while jumping to a new place: normally it moves a pixel at a time. */
  .bar.jumping {
    transition:
      transform 320ms var(--ease-travel),
      background var(--base);
  }
  .timeline.paused .bar {
    background: var(--text-3);
  }

  .badge {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
    padding: 8px 12px;
    border-radius: 12px;
    font-size: 12.5px;
    font-weight: 600;
    transition:
      background var(--base),
      color var(--base);
  }
  .badge :global(.swap) {
    gap: 6px;
  }
  /* The room above is inside, so it opens and closes with the message. */
  .opening {
    padding-top: 12px;
  }
  .badge .hint {
    font-weight: 400;
    color: var(--text-2);
  }
  .badge .spinner {
    width: 12px;
    height: 12px;
  }
  .success {
    background: var(--success-tint);
    color: var(--success);
  }
  .warning {
    color: var(--warning);
  }
  .badge.warning {
    background: var(--warning-tint);
  }
  .danger {
    background: var(--danger-tint);
    color: var(--danger);
  }
  .muted {
    background: var(--surface-2);
    color: var(--text-2);
  }
  .busy {
    background: var(--busy-tint);
    color: var(--busy);
  }

  p.warning {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0;
    font-size: 12px;
  }
  .who {
    min-width: 0;
    flex: 1;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .skip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: none;
    height: 24px;
    padding: 0 8px;
    border: 1px solid color-mix(in srgb, var(--warning) 35%, transparent);
    border-radius: var(--radius-sm);
    background: var(--warning-tint);
    color: var(--warning);
    font-size: 11.5px;
    font-weight: 600;
    transition: background var(--fast);
  }
  .skip:hover {
    background: color-mix(in srgb, var(--warning) 22%, transparent);
  }
  .skip:disabled {
    opacity: 0.6;
  }
</style>

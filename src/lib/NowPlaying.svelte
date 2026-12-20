<script lang="ts">
  import { fade } from "./motion";
  import type { RuntimeStatus } from "./api";
  import { app } from "./app.svelte";
  import { currentCover, livePosition } from "./current.svelte";
  import Cover from "./Cover.svelte";
  import Icon from "./Icon.svelte";
  import Marquee from "./Marquee.svelte";
  import { api, errorText } from "./api";
  import { formatTime, ownBadge, ownHint, showsOwnBadge } from "./status";

  let { status }: { status: RuntimeStatus } = $props();

  let current = $derived(status.queue[0]);
  let badge = $derived(ownBadge(status.sync, status.behindMs));
  let hint = $derived(ownHint(status.sync, app.interruption, app.providerName));
  let warning = $derived(status.warnings.find((w) => w.songsAhead === 0));
  const cover = currentCover(() => status);
  const playback = livePosition(() => status);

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
  <div class="art">
    <Cover url={cover.url} iconSize={22} animate />
    {#if current && !status.playback.isPlaying}
      <span class="paused-mark" transition:fade={{ duration: 120 }}><Icon name="pause" size={24} label="Paused" /></span>
    {/if}
  </div>
  <div class="meta">
    {#if current}
      {#key current.entryId}
        <p class="title" in:fade={{ duration: 220 }}><Marquee>{current.track.title}</Marquee></p>
        <p class="artist" in:fade={{ duration: 220, delay: 40 }}>
          <Marquee>{current.track.artists.join(", ")}</Marquee>
        </p>
      {/key}
    {:else}
      <p class="title">Nothing queued</p>
    {/if}
  </div>
  <!-- Guests who can't change it see it only while it's on. -->
  {#if current}
    {#if app.canControl || repeating}
    <button
      class="icon-btn repeat"
      class:on={repeating}
      aria-pressed={repeating}
      disabled={!app.canControl}
      title={app.lockedReason ?? "Repeat"}
      onclick={toggleRepeat}
    >
      <Icon name="repeat" size={15} label="Repeat" />
      {#if repeating}<span class="one" aria-hidden="true">1</span>{/if}
    </button>
    {/if}
    {#if app.autoplayCounts}
      <button
        class="icon-btn autoplay"
        class:on={status.autoplay}
        aria-pressed={status.autoplay}
        title="Autoplay"
        onclick={toggleAutoplay}
      >
        <Icon name="autoplay" size={15} label="Autoplay" />
      </button>
    {/if}
  {/if}
</section>

{#if current}
  <div class="timeline" class:paused={!status.playback.isPlaying}>
    <span class="time">{formatTime(playback.position)}</span>
    <div class="progress" aria-hidden="true" use:playback.bar>
      <div class="bar" style:transform="scaleX({playback.fraction})"></div>
    </div>
    <span class="time">{playback.duration ? formatTime(playback.duration) : "–:––"}</span>
  </div>
{/if}

<!-- Being in sync shows next to "you" in the listeners; this space is for
     anything else. -->
<div class="announce" role="status">
{#if showsOwnBadge(status)}
  <div class="badge {badge.tone}">
    {#if badge.busy}<span class="spinner"></span>{:else}<Icon name={badge.icon} size={14} />{/if}
    <span>{badge.text}</span>
    {#if hint}<span class="hint">{hint}</span>{/if}
  </div>
{/if}
</div>

{#if warning && warning.missingFor.length}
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
{/if}

<style>
  /* Laid out in the session view's column: never squeezed by the lists. */
  .now,
  .timeline,
  .announce,
  p.warning {
    flex: none;
  }

  .now {
    display: flex;
    align-items: center;
    gap: 12px;
  }

  .art {
    position: relative;
    display: grid;
    place-items: center;
    flex: none;
    width: 56px;
    height: 56px;
    overflow: hidden;
    border-radius: var(--radius);
    background: var(--surface-2);
    color: var(--text-3);
  }
  .art :global(img) {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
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
    flex: 1;
    display: grid;
  }

  .repeat,
  .autoplay {
    position: relative;
    flex: none;
    color: var(--text-3);
  }
  .repeat.on,
  .autoplay.on {
    color: var(--accent);
  }
  .repeat:disabled {
    cursor: default;
  }
  /* Its "1" says it's on. */
  .repeat.on::after {
    content: none;
  }
  /* "1": the one song repeats. */
  .repeat .one {
    position: absolute;
    right: 3px;
    bottom: 2px;
    font-size: 8.5px;
    font-weight: 700;
    line-height: 1;
  }
  .meta p {
    grid-area: 1 / 1;
    margin: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .meta .artist {
    grid-area: 2 / 1;
    color: var(--text-2);
  }
  .title {
    font-size: 14.5px;
    font-weight: 600;
  }

  .timeline {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 12px;
    color: var(--text-3);
    font-size: 11px;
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
    height: 4px;
    overflow: hidden;
    border-radius: 2px;
    background: var(--surface-3);
  }
  /* Full width, scaled from the left: a scale is drawn at fractions of a
     pixel, a width snaps to whole ones (the bar stepped about once a
     second), and it needs no layout per frame. The track's own rounded,
     clipping edge shapes it. */
  .bar {
    height: 100%;
    background: var(--accent);
    transform-origin: left;
    will-change: transform;
    transition: background var(--base);
  }
  .timeline.paused .bar {
    background: var(--text-3);
  }

  .badge {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin-top: 10px;
    padding: 6px 10px;
    border-radius: var(--radius);
    font-size: 12px;
    font-weight: 600;
  }
  .badge .hint {
    flex-basis: 100%;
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
    margin: 8px 0 0;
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

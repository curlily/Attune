<script lang="ts">
  import { fade, roll } from "../lib/motion";
  import { app } from "../lib/app.svelte";
  import { currentCover, livePosition } from "../lib/current.svelte";
  import Icon from "../lib/Icon.svelte";
  import Marquee from "../lib/Marquee.svelte";
  import { ownBadge, participantBadge, showsOwnBadge } from "../lib/status";

  let status = $derived(app.status);
  let current = $derived(status?.queue[0]);
  let badge = $derived(status ? ownBadge(status.sync, status.behindMs) : null);
  let canResync = $derived(status?.sync === "steppedOut" || status?.sync === "error");
  // The last message, in place of the states for as long as it stays.
  let notice = $derived(app.toasts.at(-1));
  /** People's states that fit; those not in sync go first. */
  const FIT = 6;
  let people = $derived(
    (status?.participants ?? [])
      .map((person) => ({ id: person.clientId, name: person.displayName, state: participantBadge(person) }))
      .sort((a, b) => Number(a.state.tone === "success") - Number(b.state.tone === "success")),
  );
  let shownPeople = $derived(people.slice(0, badge && status && showsOwnBadge(status) ? 3 : FIT));
  const cover = currentCover(() => status);
  const playback = livePosition(() => status);
</script>

{#if status}
  <h1 class="sr-only">Session</h1>
  <div class="mini" in:fade={{ duration: 200 }} data-tauri-drag-region>
    <div class="art" data-tauri-drag-region>
      {#if cover.url}
        {#key cover.url}
          <img src={cover.url} alt="" draggable="false" transition:fade={{ duration: 300 }} />
        {/key}
      {:else}
        <Icon name="music" size={20} />
      {/if}
      {#if current && !status.playback.isPlaying}
        <span class="paused-mark" transition:fade={{ duration: 120 }}><Icon name="pause" size={24} label="Paused" /></span>
      {/if}
    </div>
    <div class="song" data-tauri-drag-region>
      <div class="names" data-tauri-drag-region>
        {#key current?.entryId}
          <div in:roll out:roll={{ quick: true }}>
            <Marquee class="title">{current?.track.title ?? "Nothing queued"}</Marquee>
            <Marquee class="artist">{current?.track.artists.join(", ") ?? ""}</Marquee>
          </div>
        {/key}
      </div>
      <span class="separator"></span>
      <div class="states">
      <div class="line" role="status" data-tauri-drag-region>
        {#if notice}
          {#key notice.id}<span class="own {notice.tone}" title={notice.text} in:roll>{notice.text}</span>{/key}
        {:else if badge && showsOwnBadge(status)}
          <span class="own {badge.tone}" in:roll><Icon name={badge.icon} size={13} /> {badge.text}</span>
        {/if}
        {#if canResync && !notice}
          <button class="btn resync" onclick={() => app.resync()}>Resync</button>
        {/if}
      </div>
      {#if !notice && !canResync}
        <ul data-tauri-drag-region in:fade={{ duration: 200 }}>
          {#each shownPeople as person (person.id)}
            <li class={person.state.tone} title="{person.name}: {person.state.text}">
              <Icon name={person.state.icon} size={13} label="{person.name}: {person.state.text}" />
            </li>
          {/each}
          {#if people.length > shownPeople.length}
            <li class="more">+{people.length - shownPeople.length}</li>
          {/if}
        </ul>
      {/if}
      </div>
    </div>
    <div class="actions">
      <button
        class="icon-btn"
        title={app.pinned ? "Unpin" : "Keep on top"}
        aria-pressed={app.pinned}
        onclick={() => app.setPinned(!app.pinned)}
      >
        <Icon name="pin" label="Pin" />
      </button>
      <button class="icon-btn" title="Full view" onclick={() => app.toggleTiny()}>
        <Icon name="expand" label="Full view" />
      </button>
    </div>
    {#if current}
      <div class="progress" aria-hidden="true" use:playback.bar>
        <div class="bar" class:jumping={playback.jumping} style:transform="scaleX({playback.fraction})"></div>
      </div>
    {/if}
  </div>
{/if}

<style>
  .mini {
    position: relative;
    display: flex;
    align-items: center;
    gap: 12px;
    height: 100%;
    padding: 0 8px 0 14px;
  }

  .art {
    position: relative;
    display: grid;
    place-items: center;
    flex: none;
    width: 60px;
    height: 60px;
    overflow: hidden;
    border-radius: var(--radius);
    background: var(--surface-2);
    color: var(--text-3);
  }
  .art img {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  .actions {
    display: flex;
    flex-direction: column;
    gap: 2px;
    align-self: center;
  }

  .progress {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    height: 3px;
    background: var(--surface-2);
  }
  /* Scaled rather than sized: smooth at fractions of a pixel. */
  .bar {
    height: 100%;
    background: var(--accent);
    transform-origin: left;
    will-change: transform;
  }
  .bar.jumping {
    transition: transform 320ms var(--ease-travel);
  }

  .song {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
  }
  .names {
    display: grid;
  }
  .names > div {
    grid-area: 1 / 1;
    min-width: 0;
    line-height: 1.35;
  }
  .song :global(.title) {
    font-weight: 600;
  }
  .song :global(.artist) {
    color: var(--text-2);
    font-size: 12px;
  }

  .separator {
    height: 1px;
    flex: none;
    margin: 5px 0;
    background: var(--border-strong);
  }
  .states,
  .line,
  ul {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  /* Its button sits clear of the line above; the row hangs a little
     lower instead. */
  .states {
    gap: 0;
    height: 24px;
    margin: 1px 0 -6px;
  }
  .line > :global(:last-child) {
    margin-right: 8px;
  }
  ul {
    flex: none;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: grid;
  }
  .more {
    color: var(--text-2);
    font-size: 11.5px;
  }
  .own {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11.5px;
    white-space: nowrap;
  }
  span.own[title] {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .resync {
    height: 24px;
    padding: 0 9px;
    font-size: 11.5px;
  }
  .success {
    color: var(--success);
  }
  .warning {
    color: var(--warning);
  }
  .danger,
  .error {
    color: var(--danger);
  }
  .muted {
    color: var(--text-3);
  }
  .busy {
    color: var(--busy);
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
</style>

<script lang="ts">
  import { ListPlace, flip, fly } from "./motion";
  import { api, errorText, type RuntimeStatus } from "./api";
  import Icon from "./Icon.svelte";
  import { PROVIDER_NAMES, app } from "./app.svelte";
  import ProviderLogo from "./ProviderLogo.svelte";
  import Section from "./Section.svelte";
  import Swap from "./Swap.svelte";
  import { participantBadge } from "./status";
  import { providerColors } from "./theme";

  // Everyone in the session: a name and their music app's logo (there are
  // no accounts, so no pictures). Chips in a narrow window, cards in a wide
  // one; in sync shows as a tick alone in the chips, with its words for
  // screen readers.
  let { status }: { status: RuntimeStatus } = $props();

  const list = new ListPlace();
  $effect.pre(() => {
    void status.participants;
    list.remember();
  });

  // Removing takes two presses, as leaving does; it can't be undone.
  const CONFIRM_MS = 3000;
  const DOUBLE_CLICK_MS = 400;
  /** Room for a short name beside "Remove?", in a chip. */
  const CONFIRM_WIDTH = 160;
  let confirming = $state<string | null>(null);
  /** Keeps the card's size while it asks, so nothing moves under the mouse. */
  let confirmWidth = $state(0);
  let confirmSince = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => () => clearTimeout(timer));

  async function pressRemove(clientId: string, button: HTMLElement) {
    if (confirming === clientId) {
      if (Date.now() - confirmSince < DOUBLE_CLICK_MS) return;
      clearTimeout(timer);
      confirming = null;
      await api.removeParticipant(clientId).catch((error) => app.toast(errorText(error), "error"));
      return;
    }
    clearTimeout(timer);
    const card = button.closest("li");
    if (card && list.el) {
      // A short name's chip grows, but never so far that it wraps.
      const room = list.el.getBoundingClientRect().right - card.getBoundingClientRect().left;
      confirmWidth = Math.min(Math.max(card.offsetWidth, CONFIRM_WIDTH), room);
    }
    confirming = clientId;
    confirmSince = Date.now();
    timer = setTimeout(() => (confirming = null), CONFIRM_MS);
  }
</script>

<Section title="Listening" count={status.participants.length}>
  <ul bind:this={list.el}>
    {#each status.participants as person (person.clientId)}
      {@const badge = participantBadge(person)}
      {@const colors = providerColors(person.provider, app.mode)}
      {@const isHost = person.clientId === status.hostClientId}
      {@const tags = [person.clientId === status.clientId && "you", isHost && "host"].filter(Boolean).join(" · ")}
      {@const removable = status.canRemove && person.clientId !== status.clientId}
      {@const asking = removable && confirming === person.clientId}
      <li
        class={badge.tone}
        class:removable
        class:asking
        style:width={asking ? `${confirmWidth}px` : undefined}
        animate:flip={{ list }}
        in:fly={{ y: 10, duration: 360 }}
        out:fly={{ y: -6, duration: 160 }}
      >
        <span
          class="logo"
          title={person.provider ? (PROVIDER_NAMES[person.provider] ?? person.provider) : undefined}
          style:color={colors?.accent}
        >
          {#if colors}
            <ProviderLogo provider={person.provider} size={18} />
          {:else}
            <Icon name="music" size={16} />
          {/if}
        </span>
        <span class="who">
          <span class="name">{person.displayName}</span>
          {#if tags}
            <span
              class="tags"
              title={isHost
                ? status.othersCanControl
                  ? "Everyone can change what's playing"
                  : "Only the host can change what's playing"
                : undefined}>{tags}</span
            >
          {/if}
        </span>
        <span class="state">
          <Swap value={badge.text}>
            <Icon name={badge.icon} size={14} />
            <span class="words" class:quiet={badge.tone === "success"}>{badge.text}</span>
          </Swap>
        </span>
        {#if removable}
          <button
            class="remove"
            title="Remove"
            aria-label={asking ? `Remove ${person.displayName}?` : `Remove ${person.displayName}`}
            onclick={(event) => pressRemove(person.clientId, event.currentTarget)}
          >
            {#if asking}Remove?{:else}<Icon name="userMinus" size={14} />{/if}
          </button>
        {/if}
      </li>
    {/each}
  </ul>
</Section>

<style>
  ul {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    margin: 0;
    padding: 1px 0;
    list-style: none;
  }

  li {
    position: relative;
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    height: 36px;
    padding: 0 12px 0 10px;
    border-radius: 99px;
    background: var(--surface-1);
    box-shadow: 0 0 0 1px var(--border);
    transition:
      background var(--move),
      box-shadow var(--move);
  }
  /* Catching up stands out: its own tint and edge, not colour alone. */
  li.busy {
    background: var(--busy-tint);
    box-shadow: 0 0 0 1px color-mix(in srgb, var(--busy) 35%, transparent);
  }
  li.danger {
    background: var(--danger-tint);
    box-shadow: 0 0 0 1px color-mix(in srgb, var(--danger) 35%, transparent);
  }

  .logo {
    display: grid;
    flex: none;
    color: var(--text-2);
  }
  .who {
    display: flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
  }
  .name {
    overflow: hidden;
    font-weight: 600;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .tags {
    flex: none;
    color: var(--text-3);
    font-size: 12px;
  }

  .state {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: none;
    font-size: 12px;
    font-weight: 600;
    transition:
      color var(--base),
      opacity var(--fast);
  }
  .words.quiet {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
  }
  .success .state {
    color: var(--success);
  }
  .warning .state {
    color: var(--warning);
  }
  .danger .state {
    color: var(--danger);
  }
  .muted .state {
    color: var(--text-3);
  }
  .busy .state {
    color: var(--busy);
  }

  /* In the state's place while the card is pointed at or focused. */
  .remove {
    position: absolute;
    top: calc(50% - 13px);
    right: 5px;
    display: grid;
    flex: none;
    place-items: center;
    min-width: 26px;
    height: 26px;
    padding: 0 6px;
    border: 0;
    border-radius: 99px;
    background: transparent;
    color: var(--text-3);
    font-size: 12px;
    font-weight: 600;
    white-space: nowrap;
    opacity: 0;
    transition:
      background var(--fast),
      color var(--fast),
      opacity var(--fast);
  }
  .removable:is(:hover, :has(:focus-visible)) .remove {
    opacity: 1;
  }
  .removable:is(:hover, :has(:focus-visible)) .state {
    opacity: 0;
  }
  .remove:hover,
  .asking .remove {
    background: var(--danger-tint);
    color: var(--danger);
  }
  /* "Remove?" replaces the state, and the name makes room for it. */
  .asking .state {
    display: none;
  }
  .asking .remove {
    position: static;
    margin: 0 -7px 0 auto;
    padding: 0 10px;
    opacity: 1;
  }
  /* Nothing to point with: always there, next to the state. */
  @media (hover: none) {
    .remove {
      position: static;
      margin-right: -7px;
      opacity: 1;
    }
    .removable .state {
      opacity: 1 !important;
    }
  }

  /* Wide: cards in a grid, the name over its tags, the state in words. */
  @container page (min-width: 640px) {
    ul {
      display: grid;
      grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    }
    li {
      height: auto;
      min-height: 54px;
      padding: 8px 14px 8px 12px;
      border-radius: 14px;
    }
    .who {
      flex-direction: column;
      gap: 0;
      flex: 1;
      line-height: 1.25;
    }
    .name {
      max-width: 100%;
    }
    .words.quiet {
      position: static;
      width: auto;
      height: auto;
      overflow: visible;
      clip-path: none;
    }
  }
</style>

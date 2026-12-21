<script lang="ts">
  import { ListPlace, flip, fly } from "./motion";
  import type { RuntimeStatus } from "./api";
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
</script>

<Section title="Listening" count={status.participants.length}>
  <ul bind:this={list.el}>
    {#each status.participants as person (person.clientId)}
      {@const badge = participantBadge(person)}
      {@const colors = providerColors(person.provider, app.mode)}
      {@const isHost = person.clientId === status.hostClientId}
      {@const tags = [person.clientId === status.clientId && "you", isHost && "host"].filter(Boolean).join(" · ")}
      <li
        class={badge.tone}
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
    transition: color var(--base);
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

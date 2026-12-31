<script lang="ts">
  import { tick } from "svelte";
  import { ListPlace, easeWidth, flip, fly } from "./motion";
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
  const QUESTION_PADDING = 10;
  /** What has to stay readable of a longer name beside the question. */
  const NAME_ROOM = 48;
  let confirming = $state<string | null>(null);
  /** The cards that ask or just did, by client ID. They keep their size, so
   *  nothing beside them moves: the question opens inside. */
  let held = $state<Record<string, Held>>({});
  interface Held {
    card: number;
    /** The width of the card's end at rest, and while it asks. */
    rest: number;
    end: number;
    /** Too short a card for its name and the question: this takes all of it. */
    fills: boolean;
    padding: number;
  }
  let confirmSince = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => () => clearTimeout(timer));

  const endOf = (id: string) => list.el?.querySelector<HTMLElement>(`[data-end="${CSS.escape(id)}"]`);

  /** Ask about someone, or no one. */
  async function ask(clientId: string | null) {
    clearTimeout(timer);
    const before = confirming;
    const closing = before === null ? null : endOf(before);
    const from = closing?.getBoundingClientRect().width ?? 0;
    const opening = clientId === null ? null : endOf(clientId);
    const openFrom = opening?.getBoundingClientRect().width ?? 0;
    // Measured before anything changes, or as it was if it's still closing.
    const card = clientId && (held[clientId]?.card ?? opening?.closest("li")?.getBoundingClientRect().width);

    confirming = clientId;
    if (clientId) {
      confirmSince = Date.now();
      timer = setTimeout(() => void ask(null), CONFIRM_MS);
    }
    await tick();
    if (before && closing) {
      for (const easing of closing.getAnimations()) easing.cancel();
      void easeWidth(closing, from, closing.offsetWidth).then(() => {
        // Unless it was asked about again on the way.
        if (confirming !== before && !closing.getAnimations().length) delete held[before];
      });
    } else if (before) {
      delete held[before];
    }
    if (clientId && opening && card) {
      held[clientId] = fit(opening, card, held[clientId]?.rest ?? openFrom);
      await tick();
      void easeWidth(opening, openFrom, held[clientId].end);
    }
  }

  /** How the question fits in a card `card` px wide. */
  function fit(end: HTMLElement, card: number, rest: number): Held {
    const li = end.closest("li")!;
    const name = li.querySelector<HTMLElement>(".name")!;
    const button = end.querySelector<HTMLElement>(".remove")!;
    const words = button.querySelector<HTMLElement>(".question")!.offsetWidth;
    // The button reaches into the card's padding on the right.
    const out = -parseFloat(getComputedStyle(button).right);
    const { paddingRight, columnGap } = getComputedStyle(li);
    const beside = Math.max(rest, words + 2 * QUESTION_PADDING - out);
    const nameAt = name.getBoundingClientRect().left - li.getBoundingClientRect().left;
    const room = card - nameAt - parseFloat(columnGap) - beside - parseFloat(paddingRight);
    // Give or take a pixel: `scrollWidth` is rounded.
    if (room + 1 >= Math.min(name.scrollWidth, NAME_ROOM)) {
      return { card, rest, end: beside, fills: false, padding: QUESTION_PADDING };
    }
    const inset = parseFloat(paddingRight) - out;
    return { card, rest, end: rest, fills: true, padding: (card - 2 * inset - words) / 2 };
  }

  async function pressRemove(clientId: string) {
    if (confirming !== clientId) return ask(clientId);
    if (Date.now() - confirmSince < DOUBLE_CLICK_MS) return;
    // It keeps asking until the card goes, so the button doesn't turn back
    // on its way out; the timer puts it back if they're still here.
    try {
      await api.removeParticipant(clientId);
    } catch (error) {
      app.toast(errorText(error), "error");
      if (confirming === clientId) void ask(null);
    }
  }

  function onKey(event: KeyboardEvent) {
    if (event.key !== "Escape" || confirming === null) return;
    event.preventDefault();
    void ask(null);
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
      {@const hold = held[person.clientId]}
      <li
        class={badge.tone}
        class:removable
        class:asking
        class:fills={asking && hold?.fills}
        class:closing={hold && !asking}
        style:width={hold ? `${hold.card}px` : undefined}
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
        <span class="end" data-end={person.clientId} style:width={asking && hold ? `${hold.end}px` : undefined}>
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
              style:padding-inline={asking && hold ? `${hold.padding}px` : undefined}
              aria-label={asking ? `Remove ${person.displayName}?` : `Remove ${person.displayName}`}
              onclick={() => pressRemove(person.clientId)}
              onkeydown={onKey}
            >
              <Swap value={asking} end>
                {#if asking}<span class="question">Remove?</span>{:else}<Icon name="userMinus" size={14} />{/if}
              </Swap>
            </button>
          {/if}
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
    position: relative;
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    max-width: 100%;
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

  .logo,
  .who {
    transition: opacity var(--base) 80ms;
  }
  /* A short card has room for the question only. */
  .fills :is(.logo, .who) {
    opacity: 0;
    transition: opacity var(--fast);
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

  /* The state, with the button over it: both keep to the right edge. */
  .end {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: flex-end;
    flex: none;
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
  /* Centred, small text sits a pixel high: this puts its capitals level with
     the icon, and it on the name's baseline. */
  .words {
    translate: 0 1px;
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

  /* In the state's place while the card is pointed at or focused; it slides
     in as the queue's tools do. */
  .remove {
    --out: -7px; /* into the card's padding: the icon sits where the tick was */
    position: absolute;
    right: var(--out);
    display: inline-flex;
    align-items: center;
    flex: none;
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
    transform: translateX(4px);
    pointer-events: none;
    transition:
      background var(--base),
      color var(--base),
      opacity var(--fast),
      padding var(--move) var(--ease-travel),
      scale var(--fast) var(--ease-out),
      transform var(--base) var(--ease-arrive);
  }
  .removable:is(:hover, .asking, :has(:focus-visible)) .remove {
    opacity: 1;
    transform: none;
    pointer-events: auto;
  }
  .removable:is(:hover, .asking, :has(:focus-visible)) .state {
    opacity: 0;
  }
  .remove:hover,
  .asking .remove {
    background: var(--danger-tint);
    color: var(--danger);
  }
  .remove:active {
    scale: 0.94;
  }
  /* Nothing to point with: always there, after the state. */
  @media (hover: none) {
    .end {
      gap: 4px;
    }
    .remove {
      opacity: 1;
      transform: none;
      pointer-events: auto;
    }
    li:not(.asking) .remove {
      position: relative;
      right: 0;
      margin-right: var(--out);
    }
    .removable:not(.asking, .closing) .state {
      opacity: 1 !important;
    }
    .closing .state {
      opacity: 0;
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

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
  let confirming = $state<string | null>(null);
  /** How far a chip that asks lies over its neighbours, in a full line. */
  let overlap = $state({ left: 0, right: 0 });
  /** The state's width: the question takes at least that, so the button
   *  never moves out from under the mouse. */
  let stateWidth = $state(0);
  let confirmSince = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => () => clearTimeout(timer));

  /** Ask about someone, or no one. The end of each card involved eases
   *  between its state's width and the question's. */
  async function ask(clientId: string | null) {
    clearTimeout(timer);
    const ends = [confirming, clientId].flatMap((id) => {
      const end = list.el?.querySelector<HTMLElement>(`[data-end="${CSS.escape(id ?? "")}"]`);
      return end ? [{ id, end, from: end.getBoundingClientRect().width }] : [];
    });
    confirming = clientId;
    overlap = { left: 0, right: 0 };
    if (clientId) {
      confirmSince = Date.now();
      timer = setTimeout(() => void ask(null), CONFIRM_MS);
    }
    await tick();
    for (const { id, end, from } of ends) {
      const state = end.querySelector<HTMLElement>(".state")!.offsetWidth;
      const to = id === clientId ? Math.max(state, questionWidth(end)) : state;
      if (id === clientId) {
        stateWidth = state;
        overlap = overlapFor(end.closest("li")!, to - from);
      }
      easeWidth(end, from, to);
    }
  }

  /** The button's width once "Remove?" has rolled in, less what it takes of
   *  the card's padding. */
  function questionWidth(end: HTMLElement): number {
    const button = end.querySelector<HTMLElement>(".remove")!;
    const words = button.querySelector<HTMLElement>(".question")!;
    return words.offsetWidth + 2 * QUESTION_PADDING + parseFloat(getComputedStyle(button).marginRight);
  }
  const QUESTION_PADDING = 10;

  /** A chip grows into the free end of its line. What doesn't fit there goes
   *  over the chip beside it, so that no chip changes lines. */
  function overlapFor(card: HTMLElement, growth: number): { left: number; right: number } {
    const none = { left: 0, right: 0 };
    if (!list.el || getComputedStyle(list.el).display !== "flex") return none;
    const line = [...list.el.children].filter((other) => (other as HTMLElement).offsetTop === card.offsetTop);
    const last = line[line.length - 1];
    const width = list.el.clientWidth;
    const free = list.el.getBoundingClientRect().right - last.getBoundingClientRect().right;
    const over = Math.ceil(Math.min(growth, width - card.offsetWidth) - free);
    if (over <= 0) return none;
    return card === last ? { left: over, right: 0 } : { left: 0, right: over };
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
      <li
        class={badge.tone}
        class:removable
        class:asking
        style:margin-left={asking && overlap.left ? `${-overlap.left}px` : undefined}
        style:margin-right={asking && overlap.right ? `${-overlap.right}px` : undefined}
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
        <span class="end" data-end={person.clientId} style:min-width={asking ? `${stateWidth}px` : undefined}>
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
      box-shadow var(--move),
      margin var(--move) var(--ease-travel);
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

  /* The state, and the button that takes its place: both keep to the right
     edge, and only the one that counts gives the card's end its width. */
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
  .asking .remove {
    position: relative;
    right: 0;
    margin-right: var(--out);
    padding: 0 10px;
  }
  .asking .state {
    position: absolute;
    right: 0;
  }
  /* Over its neighbours, if it has to be: nothing shows through. */
  li.asking {
    z-index: 1;
  }
  li.busy.asking {
    background: color-mix(in srgb, var(--busy) 13%, var(--bg));
  }
  li.danger.asking {
    background: color-mix(in srgb, var(--danger) 13%, var(--bg));
  }
  /* Nothing to point with: always there, after the state. */
  @media (hover: none) {
    .end {
      gap: 4px;
    }
    .remove {
      position: relative;
      right: 0;
      margin-right: var(--out);
      opacity: 1;
      transform: none;
      pointer-events: auto;
    }
    .removable:not(.asking) .state {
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

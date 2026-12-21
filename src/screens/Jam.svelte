<script lang="ts">
  import { tick } from "svelte";
  import { app } from "../lib/app.svelte";
  import { fade, fold, moveFrom } from "../lib/motion";
  import Icon from "../lib/Icon.svelte";
  import Invite from "../lib/Invite.svelte";
  import Listeners from "../lib/Listeners.svelte";
  import NowPlaying from "../lib/NowPlaying.svelte";
  import Queue from "../lib/Queue.svelte";
  import Swap from "../lib/Swap.svelte";

  let status = $derived(app.status!);
  // The song's own art (NowPlaying also asks the music app when it has none).
  let coverUrl = $derived(app.status?.queue[0]?.track.coverUrl ?? null);
  // Stepped out or broken: the main action is getting back in.
  let canResync = $derived(status.sync === "steppedOut" || status.sync === "error");
  let alone = $derived(status.participants.length <= 1);
  // Little going on (nothing queued, one or two of you): the song takes
  // the stage rather than leaving the lists' room empty.
  let quiet = $derived(status.queue.length <= 1 && status.participants.length <= 2);
  let busy = $state(false);

  // Between quiet and busy the columns move to their new places.
  let song = $state<HTMLElement>();
  let side = $state<HTMLElement>();
  let wasQuiet: boolean | undefined;
  $effect.pre(() => {
    if (quiet === wasQuiet) return;
    const first = wasQuiet === undefined;
    wasQuiet = quiet;
    if (first || !song || !side) return;
    const [songFrom, sideFrom] = [song.getBoundingClientRect(), side.getBoundingClientRect()];
    void tick().then(() => {
      // The invite leaves at the width it had.
      const invite = alone ? null : side?.querySelector<HTMLElement>(".invite");
      if (invite) invite.style.width = `${sideFrom.width}px`;
      if (song) moveFrom(song, songFrom, true);
      if (side) moveFrom(side, sideFrom);
    });
  });

  async function toggleFollowing() {
    busy = true;
    await (canResync ? app.resync() : app.stepOut());
    busy = false;
  }
</script>

{#if status}
  <div class="jam scroll" class:quiet>
    <!-- The cover, blurred, colours the top of the page. -->
    <div class="wash" aria-hidden="true">
      {#key coverUrl}
        {#if coverUrl}
          <div transition:fade|global={{ duration: 700 }} style:background-image="url({JSON.stringify(coverUrl)})"></div>
        {/if}
      {/key}
    </div>
    <div class="np arrive" bind:this={song}>
      <NowPlaying {status}>
        {#snippet action()}
          <button
            class="btn follow"
            class:primary={canResync}
            onclick={toggleFollowing}
            aria-busy={busy}
            disabled={status.sync === "reconnecting" || status.sync === "resyncing"}
          >
            <Swap value={canResync}>
              <Icon name={canResync ? "refresh" : "eject"} size={14} />
              {canResync ? "Resync" : "Step out"}
            </Swap>
          </button>
        {/snippet}
      </NowPlaying>
    </div>
    <div class="side" bind:this={side}>
      {#if alone}
        <div class="part invite arrive" style:--i="1" transition:fold={{ duration: 380 }}><Invite /></div>
      {:else}
        <div class="part people arrive" style:--i="1" transition:fold={{ duration: 380 }}><Listeners {status} /></div>
      {/if}
      <div class="part queue arrive" style:--i="2"><Queue {status} /></div>
    </div>
  </div>
{/if}

<style>
  /* Narrow: one column, the queue taking what's left and scrolling. */
  .jam {
    position: relative;
    isolation: isolate;
    display: flex;
    flex-direction: column;
    gap: clamp(16px, 2.6cqi, 28px);
    height: 100%;
    min-width: 0;
    padding: clamp(14px, 3cqi, 36px);
    overflow: hidden;
  }

  .wash {
    position: absolute;
    inset: -80px -80px auto;
    z-index: -1;
    height: 70%;
    filter: blur(70px) saturate(1.5);
    opacity: 0.32;
    mask-image: linear-gradient(to bottom, #000 20%, transparent);
    pointer-events: none;
  }
  .wash > div {
    position: absolute;
    inset: 0;
    background-size: cover;
    background-position: center;
  }
  :global([data-mode="light"]) .wash {
    opacity: 0.2;
  }

  .np {
    display: flex;
    flex-direction: column;
    flex: none;
    min-width: 0;
  }
  .follow {
    flex: 1;
  }

  .side {
    display: flex;
    flex-direction: column;
    gap: clamp(16px, 2.2cqi, 26px);
    flex: 1 1 auto;
    min-width: 0;
    min-height: 0;
  }

  /* The people, at most two fifths of the column (never less than shows a
     third row of chips starting), then the queue. */
  .part {
    display: flex;
    flex-direction: column;
    flex: none;
    min-height: 0;
  }
  .part.people {
    max-height: max(40%, 146px);
  }
  .part.queue {
    flex: 1 1 0;
  }

  /* Wide: the cover in a column of its own, sized by the window's height so
     its controls always fit under it; the people and queue beside it. */
  @container page (min-width: 640px) {
    .jam {
      display: grid;
      grid-template-columns: auto minmax(0, 1fr);
      align-items: start;
      column-gap: clamp(24px, 3.6cqi, 52px);
    }
    .np {
      width: clamp(200px, min(calc(100cqh - 290px), 38cqi), 460px);
      max-height: 100%;
      overflow-y: auto;
      scrollbar-width: none;
    }
    .side {
      height: 100%;
    }
  }

  /* Quiet: both columns centred, the song bigger. */
  .jam.quiet {
    overflow-y: auto;
  }
  .jam.quiet .side,
  .jam.quiet .part {
    flex: none;
    /* A share of a column sized by its content would cut the listeners off. */
    max-height: none;
  }
  /* Narrow and short: the page scrolls as one, rather than the people and
     the queue each in a sliver of its own. */
  @container page (max-width: 639.9px) and (max-height: 440px) {
    .jam {
      overflow: hidden auto;
    }
    .jam .side,
    .jam .part {
      flex: none;
      max-height: none;
    }
  }
  @container page (min-width: 640px) {
    .jam.quiet {
      grid-template-columns: auto clamp(260px, 34cqi, 400px);
      justify-content: center;
      align-content: center;
      align-items: center;
    }
    .jam.quiet .np {
      width: clamp(200px, min(calc(100cqh - 230px), 40cqi), 420px);
    }
    .jam.quiet .side {
      height: auto;
    }
  }
</style>

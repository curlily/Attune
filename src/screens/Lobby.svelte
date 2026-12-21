<script lang="ts">
  import { tick } from "svelte";
  import { fold } from "../lib/motion";
  import { api, errorText, events } from "../lib/api";
  import { app } from "../lib/app.svelte";
  import CodeInput from "../lib/CodeInput.svelte";
  import Icon from "../lib/Icon.svelte";
  import ProviderLogo from "../lib/ProviderLogo.svelte";
  import Swap from "../lib/Swap.svelte";

  type Busy = "join" | "create" | "rejoin" | null;

  let code = $state("");
  let busy = $state<Busy>(null);
  let error = $state<{ kind: Exclude<Busy, null>; text: string } | null>(null);
  /** Something typed into the code can't be in one. */
  let dropped = $state(false);
  let codeInput = $state<CodeInput>();
  /** Joining, and the session turned out to exist: its songs are being found. */
  let found = $state(false);
  /** The join card's title says what joining is doing. */
  let joinTitle = $derived(
    busy !== "join" ? "Join with a code" : found ? `Finding songs in ${app.providerName}` : "Joining",
  );
  /** The code last tried, so a failed one isn't retried until it changes. */
  let tried = "";

  $effect(() => {
    const stop = events.onJoinFound(() => (found = true));
    return () => void stop.then((unlisten) => unlisten());
  });

  // Four letters in: join, no button needed.
  $effect(() => {
    if (code.length < 4) tried = "";
    else if (code !== tried && !busy) join();
  });

  async function run(kind: Exclude<Busy, null>, start: Parameters<typeof app.enter>[0]) {
    if (busy) return;
    busy = kind;
    found = false;
    error = null;
    try {
      await app.enter(start);
    } catch (failure) {
      error = { kind, text: errorText(failure) };
      if (kind === "rejoin") void app.refreshRejoin();
    } finally {
      busy = null;
      found = false;
    }
    if (error?.kind === "join") {
      await tick(); // the field is enabled again
      codeInput?.select();
    }
  }

  // A attune:// link: fill in its code and join.
  $effect(() => {
    const linked = app.linkCode;
    if (!linked || busy) return;
    app.linkCode = null;
    code = linked;
    join();
  });

  function join() {
    if (code.length !== 4) {
      error = { kind: "join", text: "A join code has four letters." };
      codeInput?.select();
      return;
    }
    tried = code;
    void run("join", () => api.joinSession(code));
  }

</script>

{#snippet failure(kind: Exclude<Busy, null>)}
  {#if error?.kind === kind}
    <p class="error-text" id="{kind}-error" role="alert" transition:fold>{error.text}</p>
  {/if}
{/snippet}

<!-- Home: centred in the window and grown with it. Which music app is
     connected, and changing it, is in the top bar. -->
<div class="home scroll">
<div class="content">
  <h2 class="display arrive">Listen together</h2>

  <div class="cards">
    <form
      class="card join arrive"
      style:--i="1"
      onsubmit={(event) => {
        event.preventDefault();
        join();
      }}
    >
      <h3>
        <Swap value={joinTitle}>
          {joinTitle}
          {#if busy === "join"}<span class="spinner"></span>{/if}
        </Swap>
      </h3>
      <p class="sr-only" role="status">{busy === "join" ? joinTitle : ""}</p>
      <CodeInput
        bind:this={codeInput}
        bind:value={code}
        disabled={busy !== null}
        busy={busy === "join"}
        describedby="join-error"
        invalid={error?.kind === "join"}
        oninput={(bad) => {
          dropped = bad;
          error = null;
        }}
      />
      {#if dropped}
        <p class="hint" role="status" transition:fold>Codes are letters only, without I or O.</p>
      {/if}
      {@render failure("join")}
    </form>

    <div class="card start arrive" style:--i="2">
      <h3>Start a session</h3>
      <p class="from">
        <span class="emblem"><ProviderLogo provider={app.connected} size={22} /></span>
        <span>With your current {app.providerName} queue</span>
      </p>
      <button class="btn wide go light" onclick={() => run("create", api.createSession)} aria-busy={busy === "create"}>
        <Swap value={busy === "create"}>
          {#if busy === "create"}
            <span class="spinner"></span> Starting…
          {:else}
            <Icon name="play" size={13} /> Start
          {/if}
        </Swap>
      </button>
    </div>
  </div>
  {@render failure("create")}

  {#if app.rejoinCode}
    <div class="rejoin arrive" style:--i="3" transition:fold>
      <p>
        <span class="code">{app.rejoinCode}</span>
        <span class="muted">Your last session</span>
      </p>
      <button
        class="btn primary small"
        aria-busy={busy === "rejoin"}
        onclick={() => run("rejoin", api.rejoinSession)}
      >
        <Swap value={busy === "rejoin"}>
          {#if busy === "rejoin"}<span class="spinner"></span> Rejoining…{:else}Rejoin{/if}
        </Swap>
      </button>
      <button
        class="icon-btn"
        title="Don't rejoin"
        onclick={async () => {
          await api.dismissRejoin();
          app.rejoinCode = null;
        }}
      >
        <Icon name="x" label="Don't rejoin" />
      </button>
    </div>
  {/if}
  {@render failure("rejoin")}
</div>
</div>

<style>
  /* Centred both ways, scrolling only when the window is too short. */
  .home {
    height: 100%;
    display: flex;
    flex-direction: column;
    justify-content: safe center;
    align-items: center;
    padding: clamp(18px, 5cqi, 64px);
  }
  .content {
    width: 100%;
    max-width: 1000px;
  }

  .cards {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: clamp(12px, 1.8cqi, 20px);
    margin-top: clamp(16px, 3cqi, 30px);
  }
  @container page (min-width: 520px) {
    .cards {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }

  .card {
    display: flex;
    flex-direction: column;
    gap: clamp(12px, 1.6cqi, 18px);
    min-width: 0;
    padding: clamp(16px, 2.4cqi, 26px);
  }
  h3 {
    margin: 0;
    font-size: clamp(15px, 1.7cqi, 19px);
    font-weight: 700;
  }
  /* The buttons line up along the cards' bottoms. */
  .go {
    margin-top: auto;
  }
  h3 :global(.swap) {
    gap: 8px;
  }
  /* The letter boxes take the room the taller card beside them leaves. */
  .join > :global(.code) {
    flex: 1;
  }

  /* Starting one is the bold card: Attune's own colours, in either mode
     and whatever the Match theme makes the accent. */
  .start {
    color: #fff;
    background:
      radial-gradient(120% 140% at 100% 0%, #c06ab8, transparent 60%),
      linear-gradient(140deg, #5a48e0, #2a1f66);
    box-shadow: 0 10px 30px rgb(58 40 170 / 0.3);
  }
  .from {
    display: flex;
    align-items: center;
    gap: 12px;
    flex: 1;
    margin: 0;
    line-height: 1.3;
  }
  .emblem {
    display: grid;
    place-items: center;
    flex: none;
    width: clamp(44px, 6cqi, 60px);
    height: clamp(44px, 6cqi, 60px);
    border-radius: 14px;
    background: rgb(255 255 255 / 0.16);
  }
  .btn.light {
    background: #fff;
    color: #3a2bb8;
  }
  .btn.light:hover {
    background: #ecebff;
  }

  .rejoin {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: clamp(12px, 1.8cqi, 20px);
    padding: 8px 8px 8px 16px;
    border-radius: 16px;
    background: var(--surface-2);
  }
  .rejoin p {
    display: flex;
    flex-direction: column;
    flex: 1;
    margin: 0;
    line-height: 1.25;
  }
  .rejoin .code {
    font-weight: 700;
    letter-spacing: 0.14em;
  }
  .rejoin .muted {
    font-size: 12px;
  }

  /* Narrow and short (down to the smallest window): everything still fits
     without scrolling. Start becomes one row. */
  @container page (max-width: 519.9px) and (max-height: 480px) {
    .home {
      padding: 14px 18px;
    }
    .cards {
      margin-top: 14px;
    }
    .card {
      gap: 10px;
      padding: 14px;
    }
    .start {
      display: grid;
      grid-template-columns: auto minmax(0, 1fr) auto;
      gap: 2px 12px;
      align-items: center;
    }
    .start h3 {
      grid-area: 1 / 2;
      align-self: end;
    }
    .from {
      display: contents;
      font-size: 12.5px;
    }
    .emblem {
      grid-area: 1 / 1 / 3 / 2;
    }
    .from > :last-child {
      grid-area: 2 / 2;
      align-self: start;
    }
    .start .go {
      grid-area: 1 / 3 / 3 / 4;
      width: auto;
      margin: 0;
    }
  }

  .hint {
    margin: 0;
    color: var(--text-2);
    font-size: 12px;
  }
  .card :global(.error-text) {
    margin: 0;
  }
</style>

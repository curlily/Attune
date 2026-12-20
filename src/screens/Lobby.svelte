<script lang="ts">
  import { tick } from "svelte";
  import { slide } from "../lib/motion";
  import { api, errorText } from "../lib/api";
  import { app } from "../lib/app.svelte";
  import CodeInput from "../lib/CodeInput.svelte";
  import Icon from "../lib/Icon.svelte";
  import ProviderLogo from "../lib/ProviderLogo.svelte";
  import { providerColors } from "../lib/theme";

  type Busy = "join" | "create" | "rejoin" | null;

  let code = $state("");
  let busy = $state<Busy>(null);
  let error = $state<{ kind: Exclude<Busy, null>; text: string } | null>(null);
  /** Something typed into the code can't be in one. */
  let dropped = $state(false);
  let codeInput = $state<CodeInput>();

  async function run(kind: Exclude<Busy, null>, start: Parameters<typeof app.enter>[0]) {
    if (busy) return;
    busy = kind;
    error = null;
    try {
      await app.enter(start);
    } catch (failure) {
      error = { kind, text: errorText(failure) };
      if (kind === "rejoin") void app.refreshRejoin();
    } finally {
      busy = null;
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
    void run("join", () => api.joinSession(code));
  }

  // Pick another app; the current one stays connected until a new one is
  // chosen, so Back on that screen returns here unchanged.
  function change() {
    app.choosingProvider = true;
  }

  let brand = $derived(providerColors(app.connected, app.mode)?.accent);
</script>

{#snippet failure(kind: Exclude<Busy, null>)}
  {#if error?.kind === kind}
    <p class="error-text" id="{kind}-error" role="alert" transition:slide={{ duration: 160 }}>{error.text}</p>
  {/if}
{/snippet}

<div class="lobby scroll">
<div class="content" bind:offsetHeight={app.lobbyHeight}>
  <div class="connected" style:--brand={brand}>
    <span class="logo"><ProviderLogo provider={app.connected} size={16} /></span>
    <span>Connected to <strong>{app.providerName}</strong></span>
    <span class="spacer"></span>
    <button class="btn ghost small" onclick={change} disabled={busy !== null}>Change</button>
  </div>

  {#if app.rejoinCode}
    <div class="rejoin" transition:slide={{ duration: 200 }}>
      <div>
        <p class="title">Rejoin {app.rejoinCode}?</p>
        <p class="muted">You were in this session.</p>
      </div>
      <div class="rejoin-actions">
        <button
          class="btn primary"
          aria-busy={busy === "rejoin"}
          onclick={() => run("rejoin", api.rejoinSession)}
        >
          {#if busy === "rejoin"}<span class="spinner"></span>{/if} Rejoin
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
    </div>
  {/if}
  {@render failure("rejoin")}

  <form
    onsubmit={(event) => {
      event.preventDefault();
      join();
    }}
  >
    <h2 class="section-title">Join a session</h2>
    <CodeInput
      bind:this={codeInput}
      bind:value={code}
      disabled={busy !== null}
      describedby="join-error"
      invalid={error?.kind === "join"}
      oninput={(bad) => {
        dropped = bad;
        error = null;
      }}
    />
    {#if dropped}
      <p class="hint" role="status" transition:slide={{ duration: 160 }}>Codes are letters only, without I or O.</p>
    {/if}
    {@render failure("join")}
    <button class="btn wide join" class:primary={code.length === 4} type="submit" aria-busy={busy === "join"}>
      {#if busy === "join"}
        <span class="spinner"></span> Joining and finding songs in {app.providerName}…
      {:else}
        Join
      {/if}
    </button>
  </form>

  <div class="or"><span>or</span></div>

  <button class="btn wide" onclick={() => run("create", api.createSession)} aria-busy={busy === "create"}>
    {#if busy === "create"}
      <span class="spinner"></span> Starting…
    {:else}
      Start a new session with your current queue
    {/if}
  </button>

  {@render failure("create")}
</div>
</div>

<style>
  /* The window fits the content (App.svelte); it scrolls only when that
     would be taller than the full window. */
  .lobby {
    height: 100%;
  }
  .content {
    padding: 14px 14px 18px;
  }

  .connected {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 36px;
    padding: 0 4px 0 11px;
    margin-bottom: 16px;
    border: 1px solid color-mix(in oklab, var(--brand, var(--accent)) 30%, var(--border));
    border-radius: var(--radius);
    background: color-mix(in oklab, var(--brand, var(--accent)) 9%, var(--surface-1));
    color: var(--text-2);
  }
  .connected strong {
    color: var(--text);
    font-weight: 600;
  }
  .logo {
    display: grid;
    color: var(--brand, var(--text));
  }
  .spacer {
    flex: 1;
  }
  .small {
    height: 26px;
    padding: 0 9px;
    font-size: 12px;
  }

  .rejoin {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 12px;
    margin-bottom: 18px;
    border: 1px solid color-mix(in srgb, var(--accent) 45%, transparent);
    border-radius: var(--radius-lg);
    background: var(--accent-tint);
  }
  .rejoin > div:first-child {
    flex: 1;
  }
  .rejoin p {
    margin: 0;
  }
  .rejoin .title {
    font-weight: 600;
  }
  .rejoin .muted {
    font-size: 12px;
  }
  .rejoin-actions {
    display: flex;
    align-items: center;
    gap: 2px;
  }

  .join {
    margin-top: 10px;
  }
  .hint {
    margin: 6px 0 0;
    color: var(--text-2);
    font-size: 12px;
  }

  .or {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 18px 0;
    color: var(--text-3);
    font-size: 12px;
  }
  .or::before,
  .or::after {
    content: "";
    flex: 1;
    height: 1px;
    background: var(--border);
  }
</style>

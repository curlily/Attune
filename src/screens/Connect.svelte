<script lang="ts">
  import { onMount } from "svelte";
  import { ListPlace, flip, fold } from "../lib/motion";
  import { fadeOverflow } from "../lib/actions";
  import { api, errorText, type ProviderAvailability, type ProviderId } from "../lib/api";
  import { PROVIDER_NAMES, app } from "../lib/app.svelte";
  import Icon from "../lib/Icon.svelte";
  import ProviderLogo from "../lib/ProviderLogo.svelte";
  import Swap from "../lib/Swap.svelte";

  const POLL_MS = 3000;

  let connecting = $state<ProviderId | null>(null);
  // Limusic's pairing code, shown in its Devices screen.
  let limusicCode = $state("");
  // This screen's own connect, or Attune's reconnecting to the last app.
  let busy = $derived(connecting ?? app.autoConnecting);
  let error = $state<{ id: ProviderId; text: string } | null>(null);

  // Keep the list fresh while this screen is open, e.g. after opening an app.
  onMount(() => {
    void app.refreshProviders();
    const timer = setInterval(() => {
      if (!connecting) void app.refreshProviders();
    }, POLL_MS);
    return () => clearInterval(timer);
  });

  // Where to get the desktop apps.
  const DOWNLOAD: Partial<Record<ProviderId, string>> = {
    Tidal: "https://tidal.com/download",
    Spotify: "https://www.spotify.com/download/windows/",
    Cider: "https://cider.sh/downloads",
    Limusic: "https://github.com/SimoHypers/limusic/releases/latest",
  };

  function describe(provider: ProviderAvailability): { state: string; note?: string; action?: string } {
    if (provider.id === app.connected) return { state: "Connected", action: "Keep" };
    if (provider.id === "Limusic") {
      if (provider.ready) {
        if (provider.paired)
          return { state: "Ready", note: "Limusic is linked. Connect to follow along.", action: "Connect" };
        return {
          state: "Not paired",
          note: "In Limusic open Devices and show a pairing code, then enter it here.",
          action: "Pair",
        };
      }
      if (provider.installed)
        return { state: "Open Limusic", note: "Open Limusic and sign in; Attune connects once it's running." };
      return { state: "Not installed" };
    }
    if (provider.id === "Cider") {
      if (provider.ready)
        return {
          state: "Ready",
          note: "Cider will ask you to allow the connection. Allow playback, queue and library access.",
          action: "Connect",
        };
      if (provider.installed)
        return { state: "Open Cider", note: "Open Cider and sign in; Attune connects once it's running." };
      return { state: "Not installed" };
    }
    if (provider.unsupported) return { state: "Not supported", note: provider.unsupported };
    if (provider.ready) return { state: "Ready", action: "Connect" };
    if (provider.inBrowser) {
      if (!provider.installed)
        return { state: "No browser", note: "Needs Microsoft Edge, Google Chrome, Brave, Brave Origin or Helium." };
      return { state: `Opens in ${provider.browser}`, action: "Open" };
    }
    if (provider.running)
      return {
        state: "Running",
        note: `${provider.displayName} restarts once to connect. Your music pauses for a few seconds.`,
        action: "Restart and connect",
      };
    if (provider.installed) return { state: "Not open", action: "Open" };
    return { state: "Not installed" };
  }

  /** Back to the lobby with the app that's still connected. */
  function back() {
    app.choosingProvider = false;
  }

  async function connect(id: ProviderId) {
    if (id === app.connected) return back();
    connecting = id;
    error = null;
    const previous = app.connected;
    try {
      // Switching: only now let go of the current app.
      if (app.connected) {
        await api.disconnectProvider();
        app.connected = null;
      }
      await api.connectProvider(id, id === "Limusic" ? limusicCode.trim() : undefined);
      limusicCode = "";
      app.connected = id;
      app.choosingProvider = false;
    } catch (failure) {
      const text = errorText(failure);
      const back = previous !== null && app.connected === null && (await reconnect(previous));
      error = {
        id,
        text:
          previous === null || app.connected === previous
            ? text
            : `${text} ${PROVIDER_NAMES[previous]} is disconnected.`,
      };
      if (!back) void app.refreshProviders();
    } finally {
      connecting = null;
    }
  }

  /** Switching failed: go back to the app from before, if it's still there. */
  async function reconnect(id: ProviderId): Promise<boolean> {
    try {
      const { providers } = await api.getProviders();
      if (!providers.find((provider) => provider.id === id)?.ready) return false;
      await api.connectProvider(id);
      app.connected = id;
      return true;
    } catch {
      return false;
    }
  }

  // Apps that can be used first, then the rest.
  let sorted = $derived(
    [...app.providers].sort((a, b) => Number(b.installed) - Number(a.installed)),
  );

  const list = new ListPlace();
  $effect.pre(() => {
    void sorted;
    list.remember();
  });
</script>

<div class="connect scroll" use:fadeOverflow>
<div class="inner">
  <h2 class="display arrive">{app.connected ? "Switch music app" : "Connect your music app"}</h2>
  {#if !app.connected}
    <p class="muted intro arrive" style:--i="1">
      Attune follows along in your own app. You keep using it for play, pause, skip
      and the queue.
    </p>
  {/if}

  {#if app.providersError}
    <p class="error-text lookup" role="alert" transition:fold>{app.providersError}</p>
  {/if}

  <div class="list" bind:this={list.el}>
  {#each sorted as provider, index (provider.id)}
    {@const info = describe(provider)}
    {@const connected = provider.id === app.connected}
    <div class="slot" animate:flip={{ list }}>
    <div class="card arrive" class:dim={!info.action} style:--i={index + 2}>
      <div class="row">
        <span class="tile"><ProviderLogo provider={provider.id} size={22} /></span>
        <span class="who">
          <span class="name">{provider.displayName}</span>
          <span class="state" class:ok={provider.ready || connected}><Swap value={info.state}>{info.state}</Swap></span>
        </span>
        {#if info.action}
          <button
            class="btn"
            class:primary={provider.ready && !connected}
            disabled={busy !== null}
            aria-busy={busy === provider.id}
            aria-label={busy === provider.id ? undefined : `${info.action} ${provider.displayName}`}
            onclick={() => connect(provider.id)}
          >
            <Swap value={busy === provider.id ? "busy" : info.action}>
              {#if busy === provider.id}
                <span class="spinner"></span> Connecting…
              {:else}
                {info.action}
              {/if}
            </Swap>
          </button>
        {:else if DOWNLOAD[provider.id] && !provider.unsupported}
          <button
            class="btn"
            aria-label="Get {provider.displayName}"
            onclick={() => api.openUrl(DOWNLOAD[provider.id]!).catch(() => {})}>Get</button
          >
        {/if}
      </div>
      {#if provider.id === "Limusic" && provider.ready && !provider.paired && !connected}
        <input
          class="code-input"
          placeholder="Pairing code from Limusic"
          maxlength="6"
          autocomplete="off"
          spellcheck="false"
          bind:value={limusicCode}
        />
      {/if}
      {#if info.note}
        <p class="note" transition:fold>{info.note}</p>
      {/if}
      {#if error?.id === provider.id}
        <p class="error-text" role="alert" transition:fold>{error.text}</p>
      {/if}
    </div>
    </div>
  {/each}
  </div>
</div>
</div>

<style>
  .connect {
    display: flex;
    flex-direction: column;
    justify-content: safe center;
    height: 100%;
    padding: clamp(16px, 4cqi, 48px) clamp(14px, 4cqi, 48px);
  }
  .inner {
    width: 100%;
    max-width: 820px;
    margin: 0 auto;
  }
  .display {
    font-size: clamp(22px, 3.4cqi, 34px);
  }

  .intro {
    max-width: 60ch;
    margin: 8px 0 0;
  }

  .list {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 8px;
    margin-top: clamp(14px, 2.4cqi, 24px);
  }
  @container page (min-width: 700px) {
    .list {
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: 12px;
    }
  }
  .slot {
    display: grid;
  }

  .card {
    display: flex;
    flex-direction: column;
    gap: 9px;
    min-width: 0;
    padding: 12px;
    transition:
      background var(--base),
      box-shadow var(--base);
  }
  .card.dim {
    background: transparent;
    box-shadow: 0 0 0 1px var(--border);
  }
  .card.dim .name {
    color: var(--text-2);
  }

  /* One line per app: its logo, its name over how it's doing, what to do. */
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .tile {
    display: grid;
    place-items: center;
    flex: none;
    width: 40px;
    height: 40px;
    border-radius: 11px;
    background: var(--surface-2);
  }
  .who {
    display: grid;
    flex: 1;
    min-width: 0;
    padding-left: 4px;
    line-height: 1.35;
  }
  .name {
    overflow: hidden;
    font-weight: 600;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .state {
    color: var(--text-2);
    font-size: 12px;
    transition: color var(--base);
  }
  .state.ok {
    color: var(--success);
  }
  .row .btn {
    flex: none;
    height: 34px;
    padding: 0 14px;
  }

  .note {
    margin: 0;
    color: var(--text-2);
    font-size: 12px;
  }
  .code-input {
    width: 100%;
    height: 34px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: 9px;
    background: var(--surface-2);
    color: var(--text);
    font: inherit;
    letter-spacing: 2px;
    text-transform: uppercase;
  }
  .code-input::placeholder {
    color: var(--text-2);
    letter-spacing: normal;
    text-transform: none;
  }
  .code-input:focus {
    outline: none;
    border-color: var(--accent, var(--success));
  }
  .card .error-text {
    margin: 0;
  }
  .lookup {
    margin: 12px 0 0;
  }
  .btn:disabled {
    opacity: 0.6;
    cursor: default;
  }
</style>

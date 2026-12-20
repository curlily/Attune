<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { fade, fly } from "./lib/motion";
  import { cubicOut } from "svelte/easing";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
  import { FULL_HEIGHT, app } from "./lib/app.svelte";
  import { api, errorText } from "./lib/api";
  import Icon from "./lib/Icon.svelte";
  import Logo from "./lib/Logo.svelte";
  import { catPose } from "./lib/status";
  import Toasts from "./lib/Toasts.svelte";
  import UpdateOffer from "./lib/UpdateOffer.svelte";
  import { updates } from "./lib/updates.svelte";
  import FirstRun from "./screens/FirstRun.svelte";
  import Connect from "./screens/Connect.svelte";
  import Lobby from "./screens/Lobby.svelte";
  import Jam from "./screens/Jam.svelte";
  import Mini from "./screens/Mini.svelte";
  import SettingsScreen from "./screens/Settings.svelte";
  import OverlaySettingsScreen from "./screens/OverlaySettings.svelte";
  import { applyTheme } from "./lib/theme";

  let failure = $state<string | null>(null);
  let windowElement: HTMLDivElement;

  // Slide in each time the window is shown from the tray. Replayed on the
  // same element, so nothing on the page (a half-typed code) is reset.
  $effect(() => {
    if (app.shown === 0 || !windowElement) return;
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    windowElement.animate(
      [
        { opacity: 0, transform: "translateY(10px) scale(0.985)" },
        { opacity: 1, transform: "none" },
      ],
      { duration: 320, easing: "cubic-bezier(0.2, 0.8, 0.2, 1)" },
    );
  });

  $effect(() => applyTheme(app.theme, app.connected, app.mode));

  // The window's own background (seen for a moment while it opens or
  // resizes) matches the page's: tauri.conf.json starts it dark.
  $effect(() => {
    const color: [number, number, number] = app.mode === "light" ? [244, 244, 246] : [17, 18, 21];
    getCurrentWebviewWindow().setBackgroundColor(color).catch(() => {});
  });

  // Only the session view can be resized (by the user); elsewhere the
  // window can't be (it starts that way, see tauri.conf.json). The lobby is
  // short, so the window fits it instead of showing empty space; other
  // screens, and a session starting, get the full height.
  const HEADER_HEIGHT = 44;
  $effect(() => {
    const inSession = app.screen === "jam";
    const window = getCurrentWindow();
    window.setResizable(inSession).catch(() => {});
    if (inSession) return;
    const fit = app.screen === "lobby" && !app.showSettings && app.lobbyHeight > 0;
    void app.setHeight(fit ? Math.min(FULL_HEIGHT, HEADER_HEIGHT + app.lobbyHeight) : FULL_HEIGHT);
  });
  let wasInSession = false;
  $effect(() => {
    const inSession = app.screen === "jam";
    if (inSession && !wasInSession && untrack(() => app.height) < FULL_HEIGHT) {
      void app.setHeight(FULL_HEIGHT);
    }
    wasInSession = inSession;
  });

  /** Esc goes back one step. */
  function onKey(event: KeyboardEvent) {
    if (event.key !== "Escape" || event.defaultPrevented || app.tiny) return;
    if (app.confirmLeave) app.confirmLeave = false;
    else if (app.showSettings) {
      // A name being typed is saved when its field loses focus.
      (document.activeElement as HTMLElement | null)?.blur();
      if (app.settingsPage === "overlay") app.settingsPage = "main";
      else app.showSettings = false;
    } else if (updates.offered && !updates.installing) updates.later();
    else if (app.choosingProvider && app.connected) app.choosingProvider = false;
  }

  // A new screen takes the focused control away: without this, Tab starts
  // over from the top and a screen reader says nothing. Back from a page,
  // focus returns to what opened it; else it goes to the title.
  let page = $derived(app.showSettings ? `settings-${app.settingsPage}` : app.screen);
  let lastPage: string | null = null;
  $effect(() => {
    const to = page;
    const from = lastPage;
    lastPage = to;
    if (from === null || from === "loading" || from === to) return;
    void tick().then(() => {
      if (document.activeElement && document.activeElement !== document.body) {
        // Still on a control of the screen that's fading out?
        const screen = document.activeElement.closest(".screen");
        if (!screen || screen === [...document.querySelectorAll(".screen")].at(-1)) return;
      }
      const opener =
        from === "settings-overlay" && to === "settings-main"
          ? "overlay-row"
          : from.startsWith("settings") && !to.startsWith("settings")
            ? "settings-button"
            : "title";
      document.getElementById(opener)?.focus();
    });
  });

  /** The window has no frame: this strip along the bottom resizes it. */
  function startResize(event: PointerEvent) {
    if (event.button !== 0 || app.screen !== "jam") return;
    event.preventDefault();
    void getCurrentWindow().startResizeDragging("South").catch(() => {});
  }

  onMount(() => {
    app.init().catch((error) => (failure = errorText(error)));
    void updates.init();
  });

  let title = $derived(
    app.showSettings
      ? app.settingsPage === "overlay"
        ? "Overlay"
        : "Settings"
      : app.screen === "jam"
        ? "Session"
        : "Attune",
  );

  // Screens rise into place; coming back from Settings (which slides in
  // from the right) slides back in from the left instead.
  let backFromSettings = false;
  let lastSettingsPage = "main";
  $effect.pre(() => {
    if (app.showSettings) backFromSettings = true;
    else lastSettingsPage = "main";
  });
  // Settings' own pages: deeper in from the right, back out from the left.
  function settingsIntroX() {
    const back = lastSettingsPage === "overlay" && app.settingsPage === "main";
    lastSettingsPage = app.settingsPage;
    return back ? -24 : 24;
  }
  function screenIntro() {
    const back = backFromSettings;
    backFromSettings = false;
    return back
      ? { x: -24, duration: 220, easing: cubicOut }
      : { y: 10, duration: 260, delay: 60, easing: cubicOut };
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="window" bind:this={windowElement}>
{#if app.tiny}
  <Mini />
{:else}
  <div class="shell" in:fade={{ duration: 200 }}>
    <!-- No window frame: the header is where the window is dragged. -->
    <header data-tauri-drag-region>
      <Logo size={22} background={false} animated pose={catPose(app.screen === "jam" ? (app.status?.sync ?? null) : null)} />
      <h1 id="title" tabindex="-1" data-tauri-drag-region>{title}</h1>
      {#if app.screen === "jam" && app.code && !app.showSettings}
        <button
          class="code"
          title="Copy the join code"
          onclick={() => app.copyCode()}
        >
          {app.code}
          <Icon name="copy" size={13} />
        </button>
      {/if}
      <span class="spacer" data-tauri-drag-region></span>
      {#if app.screen === "jam" && !app.showSettings}
        <button class="icon-btn" title="Tiny view" onclick={() => app.toggleTiny()}>
          <Icon name="shrink" label="Tiny view" />
        </button>
      {/if}
      {#if app.screen !== "loading" && app.screen !== "firstRun"}
        <button
          id="settings-button"
          class="icon-btn"
          title="Settings"
          aria-pressed={app.showSettings}
          onclick={() => (app.showSettings = !app.showSettings)}
        >
          <Icon name="cog" label={updates.offered ? "Settings, update available" : "Settings"} />
          {#if updates.offered && !app.showSettings}<span class="update-dot"></span>{/if}
        </button>
      {/if}
      <button
        class="icon-btn"
        title={app.pinned ? "Unpin" : "Keep on top"}
        aria-pressed={app.pinned}
        onclick={() => app.setPinned(!app.pinned)}
      >
        <Icon name="pin" label="Pin" />
      </button>
      <button class="icon-btn" title="Minimize to the tray" onclick={() => api.hideWindow()}>
        <Icon name="minimize" label="Minimize to the tray" />
      </button>
    </header>

    <main>
      {#if failure}
        <p class="failure" role="alert">Attune couldn't start: {failure}</p>
      {:else if app.showSettings}
        <!-- A sub-page slides in from the right; back from it, Settings
             slides in from the left. -->
        {#key app.settingsPage}
          <div class="screen" in:fly={{ x: settingsIntroX(), duration: 220, easing: cubicOut }}>
            {#if app.settingsPage === "overlay"}
              <OverlaySettingsScreen />
            {:else}
              <SettingsScreen />
            {/if}
          </div>
        {/key}
      {:else}
        {#key app.screen}
          <div
            class="screen"
            in:fly|global={screenIntro()}
            out:fade={{ duration: 80 }}
          >
            {#if app.screen === "loading"}
              <p class="loading" role="status"><span class="spinner"></span> Starting…</p>
            {:else if app.screen === "firstRun"}
              <FirstRun />
            {:else if app.screen === "connect"}
              <Connect />
            {:else if app.screen === "lobby"}
              <Lobby />
            {:else if app.screen === "jam"}
              <Jam />
            {/if}
          </div>
        {/key}
      {/if}
    </main>
  </div>
{/if}
{#if app.screen === "jam"}
  <div class="resize" onpointerdown={startResize} aria-hidden="true"></div>
{/if}
</div>

<UpdateOffer />
<Toasts />

<style>
  .window {
    position: relative;
    height: 100%;
  }

  .resize {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    z-index: 5;
    height: 5px;
    cursor: ns-resize;
  }

  .shell {
    display: grid;
    grid-template-rows: auto 1fr;
    height: 100%;
  }

  header {
    display: flex;
    align-items: center;
    gap: 4px;
    height: 44px;
    padding: 0 6px 0 14px;
    border-bottom: 1px solid var(--border);
  }

  h1 {
    margin: 0 4px 0 4px;
    font-size: 13.5px;
    font-weight: 600;
  }

  .code {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 24px;
    padding: 0 8px;
    border: 1px solid color-mix(in oklab, var(--accent) 30%, transparent);
    border-radius: var(--radius-sm);
    background: color-mix(in oklab, var(--accent) 8%, transparent);
    color: var(--text-2);
    font: 600 12px var(--font-mono);
    letter-spacing: 0.12em;
    transition:
      color var(--fast),
      border-color var(--fast);
  }
  .code:hover {
    color: var(--text);
    border-color: var(--border-strong);
  }

  .update-dot {
    position: absolute;
    top: 3px;
    right: 3px;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent);
  }

  h1:focus {
    outline: none;
  }

  /* Only if starting takes a moment. */
  .loading {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    height: 100%;
    margin: 0;
    color: var(--text-2);
    animation: appear 200ms 300ms both;
  }
  @keyframes appear {
    from {
      opacity: 0;
    }
  }

  .spacer {
    flex: 1;
  }

  main {
    position: relative;
    min-height: 0;
  }

  .screen {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
  }

  .failure {
    margin: 16px;
    color: var(--danger);
  }
</style>

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { fade, squeeze } from "./lib/motion";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
  import { MIN_HEIGHT, MIN_WIDTH, app } from "./lib/app.svelte";
  import { api, errorText } from "./lib/api";
  import Icon, { type IconName } from "./lib/Icon.svelte";
  import Logo from "./lib/Logo.svelte";
  import Swap from "./lib/Swap.svelte";
  import { catPose } from "./lib/status";
  import Toasts from "./lib/Toasts.svelte";
  import UpdateOffer from "./lib/UpdateOffer.svelte";
  import { updates } from "./lib/updates.svelte";
  import { prepareHandoff } from "./lib/handoff";
  import FirstRun from "./screens/FirstRun.svelte";
  import Connect from "./screens/Connect.svelte";
  import Lobby from "./screens/Lobby.svelte";
  import Jam from "./screens/Jam.svelte";
  import Mini from "./screens/Mini.svelte";
  import SettingsScreen from "./screens/Settings.svelte";
  import OverlaySettingsScreen from "./screens/OverlaySettings.svelte";
  import { applyTheme, providerColors } from "./lib/theme";
  import ProviderLogo from "./lib/ProviderLogo.svelte";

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
      { duration: 320, easing: "cubic-bezier(0.25, 0.8, 0.25, 1)" },
    );
  });

  $effect(() => applyTheme(app.theme, app.connected, app.mode));

  // The window's own background (seen for a moment while it opens or
  // resizes) matches the page's: tauri.conf.json starts it dark.
  $effect(() => {
    const color: [number, number, number] = app.mode === "light" ? [251, 251, 253] : [20, 20, 22];
    getCurrentWebviewWindow().setBackgroundColor(color).catch(() => {});
  });

  // Any size from the smallest up; only a session goes shorter, into the
  // tiny view. Coming out of one, a window that's now too small grows.
  $effect(() => {
    const inSession = app.screen === "jam";
    void app.applyLimits(inSession);
    const small = untrack(() => app.height) < MIN_HEIGHT || window.innerWidth < MIN_WIDTH;
    if (!inSession && small) void app.leaveTiny();
  });

  // Into the tiny view and out of it, the cover goes along.
  let shell = $state<HTMLElement>();
  let mini = $state<HTMLElement>();
  let wasTiny: boolean | undefined;
  $effect.pre(() => {
    const tiny = app.tiny;
    if (tiny === wasTiny) return;
    const leaving = untrack(() => (wasTiny ? mini : shell));
    wasTiny = tiny;
    if (!leaving) return;
    const arrive = prepareHandoff(leaving, app.sizeBefore);
    void tick().then(() => {
      const view = tiny ? mini : shell;
      if (view) arrive(view);
    });
  });

  /** On a page opened from another one: Settings, or switching music app. */
  let canGoBack = $derived(app.showSettings || (app.choosingProvider && app.screen === "connect" && app.connected !== null));

  function back() {
    if (app.showSettings) {
      // A name being typed is saved when its field loses focus.
      (document.activeElement as HTMLElement | null)?.blur();
      if (app.settingsPage === "overlay") app.settingsPage = "main";
      else app.showSettings = false;
    } else app.choosingProvider = false;
  }

  /** Esc goes back one step. */
  function onKey(event: KeyboardEvent) {
    if (event.key !== "Escape" || event.defaultPrevented || app.tiny) return;
    if (app.confirmLeave) app.confirmLeave = false;
    else if (app.showSettings) back();
    else if (updates.offered && !updates.installing) updates.later();
    else if (canGoBack) back();
  }

  // A new screen takes the focused control away: without this, Tab starts
  // over from the top and a screen reader says nothing. Back from a page,
  // focus returns to what opened it; else it goes to the title.
  let page = $derived(app.showSettings ? `settings-${app.settingsPage}` : app.screen);
  let lastPage: string | null = null;

  // Deeper pages come up from below; going back, the one before comes down
  // from above. (app.css's .arrive reads it, per screen.)
  const DEPTH = ["loading", "firstRun", "connect", "lobby", "jam", "settings-main", "settings-overlay"];
  let from = $state(10);
  let depth = 0;
  $effect.pre(() => {
    const to = DEPTH.indexOf(page);
    if (to !== depth) from = to > depth ? 10 : -10;
    depth = to;
  });

  $effect(() => {
    const to = page;
    const from = lastPage;
    lastPage = to;
    if (from === null || from === "loading" || from === to) return;
    void tick().then(() => {
      if (document.activeElement && document.activeElement !== document.body) {
        // Still on a control of the screen that's fading out, or on Back,
        // which goes with it?
        const screen = document.activeElement.closest(".screen");
        const onBack = document.activeElement.id === "back";
        if (onBack ? false : !screen || screen === [...document.querySelectorAll(".screen")].at(-1)) return;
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

  /** The window has no frame: strips along its bottom and right edges, and
   *  the corner between them, resize it. */
  function startResize(event: PointerEvent, edge: "South" | "East" | "SouthEast") {
    if (event.button !== 0) return;
    event.preventDefault();
    void getCurrentWindow().startResizeDragging(edge).catch(() => {});
  }

  /** Clicking the cat boops it. */
  let boop = $state(0);
  let inSession = $derived(app.screen === "jam" && !app.showSettings);

  function leave() {
    if (app.pressLeave()) void app.leave();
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
  // Seen only where there's a way back from; elsewhere the cat stands for
  // Attune and the title is for screen readers.
  let shownTitle = $derived(app.showSettings ? title : "Music app");

  let width = $state(window.innerWidth);
  /** As in the styles: the top bar's words need more than this. */
  const NARROW = 560;
</script>

<!-- What copying did, on the button itself. -->
{#snippet copyMark(at: string, icon: IconName)}
  <span class="mark" class:done={app.copied === at}>
    <Icon name={icon} size={14} />
    <Icon name="check" size={14} />
  </span>
{/snippet}

<svelte:window onkeydown={onKey} bind:innerWidth={width} />

<div class="window" bind:this={windowElement}>
{#if app.tiny}
  <div class="view" bind:this={mini} out:fade={{ duration: 90 }}><Mini /></div>
{:else}
  <div class="view shell" bind:this={shell} out:fade={{ duration: 90 }}>
    <!-- No window frame: the header is where the window is dragged. -->
    <header data-tauri-drag-region>
      <button class="cat" title="Attune" onclick={() => boop++}>
        <Logo
          size={26}
          background={false}
          animated
          drag={false}
          {boop}
          pose={catPose(app.screen === "jam" ? (app.status?.sync ?? null) : null)}
        />
        {#key boop}
          {#if boop}<span class="note" aria-hidden="true"><Icon name="music" size={12} /></span>{/if}
        {/key}
        <span class="sr-only">Attune</span>
      </button>
      <h1 id="title" tabindex="-1" class="sr-only">{title}</h1>
      <p class="sr-only" role="status">{app.copied ? "Copied" : ""}</p>
      {#if canGoBack}
        <div class="slot" transition:squeeze>
          <button id="back" class="icon-btn" title="Back" onclick={back}><Icon name="back" label="Back" /></button>
          <span class="title" aria-hidden="true"><Swap value={shownTitle}>{shownTitle}</Swap></span>
        </div>
      {/if}
      {#if inSession && app.code && !(app.confirmLeave && width <= NARROW)}
        <div class="slot" transition:squeeze>
          <button class="chip code" title="Copy the join code" onclick={() => app.copyCode("bar-code")}>
            {app.code}
            {@render copyMark("bar-code", "copy")}
          </button>
          {#if width > NARROW}
            <button class="chip invite" title="Copy invite link" onclick={() => app.copyLink("bar-link")}>
              {@render copyMark("bar-link", "userPlus")}
              Invite
            </button>
          {/if}
        </div>
      {/if}
      <span class="spacer" data-tauri-drag-region></span>
      {#if app.screen === "lobby" && !app.showSettings && app.connected}
        <div class="slot" transition:squeeze>
          <button class="chip" title="Change music app" onclick={() => (app.choosingProvider = true)}>
            <span class="brand" style:color={providerColors(app.connected, app.mode)?.accent}>
              <ProviderLogo provider={app.connected} size={15} />
            </span>
            {app.providerName}
          </button>
        </div>
      {/if}
      {#if inSession}
        <div class="slot" transition:squeeze>
          <button
            class="leave"
            class:confirm={app.confirmLeave}
            title="Leave the session"
            aria-label={app.confirmLeave ? "Leave session?" : "Leave"}
            onclick={leave}
          >
            <Icon name="logout" size={15} />
            <Swap value={`${app.confirmLeave} ${width > NARROW}`}>
              {#if app.confirmLeave}<span class="words">Leave session?</span>
              {:else if width > NARROW}<span class="words">Leave</span>{/if}
            </Swap>
          </button>
        </div>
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
          {#if updates.offered && !app.showSettings}<span class="update-dot" transition:fade={{ duration: 200 }}></span>{/if}
        </button>
      {/if}
      <span class="rule" aria-hidden="true"></span>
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
      {:else}
        {#key page}
          <div
            class="screen"
            style:--from="{from}px"
            in:fade={{ duration: 120 }}
            out:fade={{ duration: 90 }}
          >
            {#if app.showSettings}
              {#if app.settingsPage === "overlay"}
                <OverlaySettingsScreen />
              {:else}
                <SettingsScreen />
              {/if}
            {:else if app.screen === "loading"}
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
<div class="resize south" onpointerdown={(event) => startResize(event, "South")} aria-hidden="true"></div>
<div class="resize east" onpointerdown={(event) => startResize(event, "East")} aria-hidden="true"></div>
<div class="resize corner" onpointerdown={(event) => startResize(event, "SouthEast")} aria-hidden="true"></div>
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
    z-index: 5;
  }
  .south {
    left: 0;
    right: 0;
    bottom: 0;
    height: 5px;
    cursor: ns-resize;
  }
  .east {
    top: 52px;
    right: 0;
    bottom: 0;
    width: 5px;
    cursor: ew-resize;
  }
  .corner {
    right: 0;
    bottom: 0;
    width: 12px;
    height: 12px;
    cursor: nwse-resize;
  }

  /* The full window or the tiny view; both while one gives way. */
  .view {
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    height: 100%;
  }
  .shell {
    display: grid;
    grid-template-rows: auto 1fr;
  }
  /* The cover on its way from the tiny view (lib/handoff.ts) passes over
     the top bar and out of the columns that would cut it off. */
  .shell:global(.landing) main {
    z-index: 4;
  }
  .shell:global(.landing) :global(:is(.jam, .np)) {
    overflow: visible;
  }

  /* The top bar: the cat, the session's code, then the window's own
     buttons. The page shows through it, blurred, as content scrolls up. */
  header {
    position: relative;
    z-index: 3;
    display: flex;
    align-items: center;
    gap: 4px;
    height: 52px;
    padding: 0 8px 0 6px;
    border-bottom: 1px solid var(--border);
    background: var(--bar);
    backdrop-filter: blur(20px) saturate(1.6);
  }

  /* What comes and goes with the page, opening its own room in the bar. */
  .slot {
    display: flex;
    align-items: center;
    flex: none;
    gap: 4px;
    white-space: nowrap;
  }
  /* The bar drags the window through it. */
  .title {
    margin-right: 6px;
    font-family: var(--font-display);
    font-size: 16px;
    font-weight: 600;
    pointer-events: none;
  }

  .cat {
    position: relative;
    display: grid;
    place-items: center;
    width: 44px;
    height: 44px;
    padding: 0;
    border: 0;
    border-radius: 12px;
    background: none;
    color: var(--text);
    transition: background var(--fast);
  }
  .cat:hover {
    background: var(--surface-2);
  }
  /* A note pops out of a boop. */
  .note {
    position: absolute;
    top: 2px;
    right: 1px;
    color: var(--accent);
    opacity: 0;
    pointer-events: none;
    animation: note 900ms var(--ease-out);
  }
  @keyframes note {
    0% {
      opacity: 0;
      transform: translate(-4px, 6px) scale(0.5);
    }
    30% {
      opacity: 1;
      transform: translate(6px, -8px) rotate(10deg);
    }
    100% {
      opacity: 0;
      transform: translate(12px, -22px) rotate(-8deg);
    }
  }

  .chip {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    height: 32px;
    padding: 0 12px;
    border: 0;
    border-radius: 99px;
    background: var(--surface-2);
    color: var(--text);
    font-size: 12.5px;
    font-weight: 600;
    white-space: nowrap;
    transition:
      background var(--fast),
      transform var(--fast) var(--ease-out);
  }
  .chip:active,
  .leave:active {
    transform: scale(0.97);
  }
  .chip:hover {
    background: var(--surface-3);
  }
  .chip.code {
    letter-spacing: 0.14em;
    font-weight: 700;
  }
  .chip.code .mark {
    color: var(--text-2);
  }
  .mark {
    display: grid;
  }
  .mark > :global(svg) {
    grid-area: 1 / 1;
    transition:
      opacity var(--fast),
      transform var(--base) var(--ease-spring);
  }
  .mark > :global(svg:last-child) {
    opacity: 0;
    color: var(--success);
    transform: scale(0.5);
  }
  .mark.done > :global(svg:first-child) {
    opacity: 0;
    transform: scale(0.5);
  }
  .mark.done > :global(svg:last-child) {
    opacity: 1;
    transform: none;
  }
  .chip.invite {
    background: none;
    color: var(--accent);
  }
  .chip.invite:hover {
    background: var(--accent-tint);
  }
  .brand {
    display: grid;
  }

  .leave {
    display: inline-flex;
    align-items: center;
    height: 32px;
    padding: 0 9px;
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--danger);
    font-size: 12.5px;
    font-weight: 600;
    white-space: nowrap;
    transition:
      background var(--base),
      transform var(--fast) var(--ease-out);
  }
  .words {
    padding-left: 6px;
  }
  .leave:hover,
  .leave.confirm {
    background: var(--danger-tint);
  }

  .rule {
    width: 1px;
    height: 20px;
    margin: 0 4px;
    background: var(--border-strong);
  }

  .update-dot {
    position: absolute;
    top: 4px;
    right: 4px;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent);
  }

  #title:focus {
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

  /* Each screen lays itself out by the room it has, wide and tall: */
  .screen {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    container: page / size;
  }

  .failure {
    margin: 16px;
    color: var(--danger);
  }
</style>

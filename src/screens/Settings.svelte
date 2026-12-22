<script lang="ts">
  import { fadeOverflow, radioKeys } from "../lib/actions";
  import { fade, fold } from "../lib/motion";
  import { api, errorText } from "../lib/api";
  import { app } from "../lib/app.svelte";
  import Icon from "../lib/Icon.svelte";
  import ProviderLogo from "../lib/ProviderLogo.svelte";
  import Swap from "../lib/Swap.svelte";
  import { updates } from "../lib/updates.svelte";

  let name = $state(app.settings?.displayName ?? "");
  let serverUrl = $state(app.settings?.serverUrl ?? "");
  let error = $state<string | null>(null);
  let serverError = $state<string | null>(null);
  const SOURCE = "https://github.com/curlily/Attune";
  let aboutError = $state<string | null>(null);
  async function open(opening: Promise<void>) {
    aboutError = null;
    try {
      await opening;
    } catch (failure) {
      aboutError = errorText(failure);
    }
  }
  // Server address, updates, bug reports and licences: folded away until asked for.
  let advancedOpen = $state(false);
  // The address is kept out of sight (screen sharing) until asked for.
  let revealServer = $state(false);
  let serverInput = $state<HTMLInputElement>();
  let autostart = $state<boolean | null>(null);
  api.getAutostart().then((enabled) => (autostart = enabled), () => (autostart = null));

  async function toggleAutostart() {
    if (autostart === null) return;
    try {
      autostart = await api.setAutostart(!autostart);
    } catch (failure) {
      error = errorText(failure);
    }
  }

  // The music app Attune connected last, by name, for the switch below.
  let lastProviderName = $derived(
    app.providers.find((provider) => provider.id === app.settings?.lastProvider)?.displayName ?? null,
  );

  async function toggleStartMusicApp() {
    if (!app.settings) return;
    try {
      app.settings = await api.updateSettings({ startMusicApp: !app.settings.startMusicApp });
    } catch (failure) {
      error = errorText(failure);
    }
  }
  // Only the host's setting counts: someone else's is shown but can't be
  // changed while they're in that session.
  let controlLocked = $derived(app.screen === "jam" && !app.isHost && app.status?.hostClientId != null);
  let controlTitle = $derived(
    controlLocked
      ? `Set by ${app.hostName ?? "the host"}`
      : undefined,
  );

  async function toggleControl() {
    if (!app.settings || controlLocked) return;
    try {
      app.settings = await api.updateSettings({ othersCanControl: !app.settings.othersCanControl });
    } catch (failure) {
      error = errorText(failure);
    }
  }

  async function toggleDiscord() {
    if (!app.settings) return;
    try {
      app.settings = await api.updateSettings({ discordPresence: !app.settings.discordPresence });
    } catch (failure) {
      error = errorText(failure);
    }
  }

  async function toggleListenAlong() {
    if (!app.settings) return;
    try {
      app.settings = await api.updateSettings({
        discordListenAlong: !app.settings.discordListenAlong,
      });
    } catch (failure) {
      error = errorText(failure);
    }
  }

  const MODE_LABEL = { flash: "Flash", persistent: "Persistent" };
  const CORNER_LABEL = {
    topLeft: "Top left",
    topRight: "Top right",
    bottomLeft: "Bottom left",
    bottomRight: "Bottom right",
  };
  // What the Overlay row says without opening it.
  let overlaySummary = $derived.by(() => {
    const overlay = app.settings?.overlay;
    if (!overlay?.enabled) return "Off";
    return `${MODE_LABEL[overlay.mode]} · ${CORNER_LABEL[overlay.corner]}`;
  });

  let saved = $state(false);
  let savedTimer: ReturnType<typeof setTimeout> | undefined;
  let serverSaved = $state(false);
  let serverSavedTimer: ReturnType<typeof setTimeout> | undefined;

  let serverChanged = $derived(serverUrl.trim() !== (app.settings?.serverUrl ?? ""));
  let inJam = $derived(app.screen === "jam");

  let nameError = $state<string | null>(null);
  /** Saved like the switches: when it's done being typed. */
  async function saveName() {
    if (name.trim() === (app.settings?.displayName ?? "")) {
      nameError = null;
      return;
    }
    nameError = null;
    try {
      app.settings = await api.updateSettings({ displayName: name });
      name = app.settings.displayName ?? "";
      saved = true;
      clearTimeout(savedTimer);
      savedTimer = setTimeout(() => (saved = false), 2000);
    } catch (failure) {
      nameError = errorText(failure);
    }
  }

  async function saveServer(event: SubmitEvent) {
    event.preventDefault();
    serverError = null;
    try {
      app.settings = await api.updateSettings({ serverUrl });
      serverUrl = app.settings.serverUrl;
      serverSaved = true;
      clearTimeout(serverSavedTimer);
      serverSavedTimer = setTimeout(() => (serverSaved = false), 2000);
    } catch (failure) {
      serverError = errorText(failure);
    }
  }

  /** After "Check for updates": a found update shows its own offer. */
  let updateResult = $state<string | null>(null);
  async function checkUpdates() {
    updateResult = null;
    try {
      const found = await updates.check();
      updateResult = found ? null : "You have the latest version.";
    } catch (failure) {
      updateResult = errorText(failure);
    }
  }

  /** After "Save log": where it went, or what went wrong. */
  let logResult = $state<string | null>(null);
  async function saveLog() {
    logResult = null;
    try {
      const path = await api.saveLog();
      logResult = `Saved as ${path.split(/[\\/]/).pop()}`;
    } catch (failure) {
      logResult = errorText(failure);
    }
  }

  async function disconnect() {
    // Leaves the session too: asks again, like "Leave".
    if (inJam && !app.pressLeave()) return;
    try {
      await api.disconnectProvider();
      app.connected = null;
      app.status = null;
      app.code = null;
      app.showSettings = false;
    } catch (failure) {
      error = errorText(failure);
    }
  }
</script>

<div class="settings-page scroll" use:fadeOverflow>
  {#if updates.available}
    <div class="group arrive" transition:fold>
      <button class="switch-row nav-row update" onclick={() => updates.show()}>
        <span class="switch-label">Attune {updates.available.version} is available</span>
        <span class="nav-arrow"><Icon name="chevron" size={14} /></span>
      </button>
    </div>
  {/if}

  <section class="arrive" style:--i="0">
  <form
    onsubmit={(event) => {
      event.preventDefault();
      void saveName();
    }}
  >
    <div class="label-row">
      <label class="label" for="name">Your name</label>
      <span class="saved" role="status">{#if saved}<span transition:fade={{ duration: 160 }}><Icon name="check" size={12} /> Saved</span>{/if}</span>
    </div>
    <input
      id="name"
      class="field"
      bind:value={name}
      onblur={saveName}
      maxlength="32"
      autocomplete="off"
      aria-invalid={nameError !== null}
      aria-describedby="name-error"
    />
    {#if nameError}
      <p class="error-text" id="name-error" role="alert" transition:fold>{nameError}</p>
    {/if}
    {#if inJam}
      <p class="hint">Others see a new name the next time you join a session.</p>
    {/if}
  </form>
  {#if error}<p class="error-text" role="alert" transition:fold>{error}</p>{/if}
  </section>

  <section class="arrive" style:--i="1">
  <h2 class="section-title">Music app</h2>
  <div class="group">
    <div class="switch-row">
      {#if app.connected}
        <ProviderLogo provider={app.connected} size={18} />
        <span class="switch-label">{app.providerName}</span>
        <button class="btn small" class:confirm={inJam && app.confirmLeave} onclick={disconnect}>
          <Swap value={`${inJam} ${app.confirmLeave}`}>
            {!inJam ? "Disconnect" : app.confirmLeave ? "Leave session?" : "Leave and disconnect"}
          </Swap>
        </button>
      {:else}
        <span class="muted">Not connected</span>
      {/if}
    </div>
  </div>
  </section>

  <section class="arrive" style:--i="2">
  <h2 class="section-title">Theme</h2>
  <div class="segmented" role="radiogroup" aria-label="Theme" use:radioKeys>
    <button role="radio" aria-checked={app.theme === "attune"} tabindex={app.theme === "attune" ? 0 : -1} onclick={() => app.setTheme("attune")}>
      Attune
    </button>
    <button role="radio" aria-checked={app.theme === "auto"} tabindex={app.theme === "auto" ? 0 : -1} onclick={() => app.setTheme("auto")}>
      {#if app.connected}<ProviderLogo provider={app.connected} size={13} />{/if}
      Match {app.connected ? app.providerName : "music app"}
    </button>
  </div>
  </section>

  <section class="arrive" style:--i="3">
  <h2 class="section-title">Sessions</h2>
  <div class="group">
  <button
    class="switch-row"
    role="switch"
    aria-checked={app.autoRemove}
    onclick={() => app.setAutoRemove(!app.autoRemove)}
  >
    <span class="switch-label">Remove songs not everyone has</span>
    <span class="switch" class:on={app.autoRemove}><span></span></span>
  </button>

  <button
    class="switch-row"
    role="switch"
    aria-checked={app.settings?.othersCanControl === true}
    disabled={controlLocked}
    title={controlTitle}
    onclick={toggleControl}
  >
    <span class="switch-text">
      <span class="switch-label">Allow others to change what's playing</span>
      <span class="switch-hint">
        {#if controlLocked}
          {app.hostName ?? "The host"} hosts this session, so their setting counts
        {:else}
          Playback and the queue, when you host a session
        {/if}
      </span>
    </span>
    <span class="switch" class:on={app.settings?.othersCanControl === true}><span></span></span>
  </button>
  </div>
  </section>

  <section class="arrive" style:--i="4">
  <h2 class="section-title">Discord and overlay</h2>
  <div class="group">
  <button
    class="switch-row"
    role="switch"
    aria-checked={app.settings?.discordPresence === true}
    onclick={toggleDiscord}
  >
    <span class="switch-text">
      <span class="switch-label">Show on Discord</span>
      <span class="switch-hint">"Listening to" the song you're playing, on your profile</span>
    </span>
    <span class="switch" class:on={app.settings?.discordPresence === true}><span></span></span>
  </button>

  {#if app.settings?.discordPresence}
    <button
      class="switch-row"
      role="switch"
      aria-checked={app.settings.discordListenAlong === true}
      onclick={toggleListenAlong}
      transition:fold
    >
      <span class="switch-text">
        <span class="switch-label">Listen along button</span>
        <span class="switch-hint">In a session, lets anyone who sees your status join with its code</span>
      </span>
      <span class="switch" class:on={app.settings.discordListenAlong === true}><span></span></span>
    </button>
  {/if}

  <button id="overlay-row" class="switch-row nav-row" onclick={() => (app.settingsPage = "overlay")}>
    <span class="switch-text">
      <span class="switch-label">Overlay</span>
      <span class="switch-hint">Notifications over games</span>
    </span>
    <span class="nav-value">{overlaySummary}</span>
    <span class="nav-arrow"><Icon name="chevron" size={14} /></span>
  </button>
  </div>
  </section>

  <section class="arrive" style:--i="5">
  <h2 class="section-title">Startup</h2>
  <div class="group">
  <button
    class="switch-row"
    role="switch"
    aria-checked={autostart === true}
    disabled={autostart === null}
    onclick={toggleAutostart}
  >
    <span class="switch-label">Start with Windows</span>
    <span class="switch" class:on={autostart === true}><span></span></span>
  </button>

  {#if autostart === true}
    <button
      class="switch-row"
      role="switch"
      aria-checked={app.settings?.startMusicApp === true}
      onclick={toggleStartMusicApp}
      transition:fold
    >
      <span class="switch-text">
        <span class="switch-label">Start your music app too</span>
        <span class="switch-hint">
          {#if lastProviderName}
            Opens {lastProviderName} and connects to it
          {:else}
            Opens the music app you connected last and connects to it
          {/if}
        </span>
      </span>
      <span class="switch" class:on={app.settings?.startMusicApp === true}><span></span></span>
    </button>
  {/if}
  </div>
  </section>

  <section class="arrive" style:--i="6">
  <button class="advanced-head" aria-expanded={advancedOpen} onclick={() => (advancedOpen = !advancedOpen)}>
    <span class="section-title">Advanced settings</span>
    <span class="chevron" class:collapsed={!advancedOpen}><Icon name="chevron" size={14} /></span>
  </button>

  {#if advancedOpen}
    <div class="advanced" transition:fold={{ duration: 340 }}>
      <form onsubmit={saveServer}>
        <label class="label" for="server">Server address</label>
        {#if revealServer}
          <input
            id="server"
            class="field mono"
            bind:this={serverInput}
            bind:value={serverUrl}
            autocomplete="off"
            spellcheck="false"
          />
        {:else}
          <button
            id="server"
            type="button"
            class="field reveal"
            onclick={async () => {
              revealServer = true;
              await Promise.resolve();
              serverInput?.focus();
            }}
          >
            <span class="dots" aria-hidden="true">••••••••••••••••</span>
            <span>Click to reveal</span>
          </button>
        {/if}
        <p class="hint">Change this only if you run your own Attune server.</p>
        {#if serverError}
          <p class="error-text" role="alert" transition:fold>{serverError}</p>
        {/if}
        <button
          class="btn wide"
          class:primary={serverChanged}
          type="submit"
          disabled={!serverChanged && !serverSaved}
        >
          <Swap value={serverSaved}>{#if serverSaved}<Icon name="check" size={14} /> Saved{:else}Save{/if}</Swap>
        </button>
      </form>

      <h3 class="section-title">Updates</h3>
      <div class="app-row">
        <span>Attune {updates.version ?? ""}</span>
        <span class="spacer"></span>
        <button
          class="btn small"
          aria-busy={updates.checking}
          disabled={updates.checking || updates.installing}
          onclick={checkUpdates}
        >
          <Swap value={updates.checking}>{updates.checking ? "Checking…" : "Check for updates"}</Swap>
        </button>
      </div>
      {#if updateResult}
        <p class="hint" role="status" transition:fold>{updateResult}</p>
      {/if}

      <h3 class="section-title">Bug reports</h3>
      <div class="app-row">
        <button class="btn small" onclick={saveLog}>Save log</button>
      </div>
      {#if logResult}
        <p class="hint" role="status" transition:fold>{logResult}</p>
      {/if}

      <h3 class="section-title">About</h3>
      <div class="app-row">
        <button class="btn small" onclick={() => open(api.openUrl(SOURCE))}>Source code</button>
        <button class="btn small" onclick={() => open(api.openNotices())}>Licences</button>
      </div>
      {#if aboutError}
        <p class="error-text" role="alert" transition:fold>{aboutError}</p>
      {/if}
    </div>
  {/if}
  </section>

</div>

<style>
  .label-row {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
  }
  .saved > span {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: var(--success);
    font-size: 11.5px;
  }
  .confirm,
  .confirm:hover {
    background: var(--danger-tint);
    color: var(--danger);
  }
  .nav-row.update {
    color: var(--accent);
  }
  .mono {
    font-family: var(--font-mono);
    font-size: 12px;
  }
  .hint {
    margin: 5px 0 0;
    color: var(--text-3);
    font-size: 11.5px;
  }
  form .btn {
    margin-top: 16px;
  }
  form .btn:disabled {
    opacity: 0.55;
    cursor: default;
  }

  .reveal {
    display: flex;
    align-items: center;
    justify-content: space-between;
    color: var(--text-2);
    font-size: 12px;
    cursor: pointer;
  }
  .reveal:hover {
    color: var(--text);
  }
  .reveal .dots {
    color: var(--text-3);
    letter-spacing: 0.1em;
  }

  .nav-value {
    color: var(--text-2);
    font-size: 12px;
    white-space: nowrap;
  }
  .nav-arrow {
    color: var(--text-3);
    transform: rotate(-90deg);
    transition:
      color var(--fast),
      transform var(--base) var(--ease-out);
  }
  .nav-row:hover .nav-arrow {
    color: var(--text);
    transform: translateX(3px) rotate(-90deg);
  }

  .app-row {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .spacer {
    flex: 1;
  }
  .small {
    flex: none;
    white-space: nowrap;
  }

  .advanced-head {
    display: flex;
    align-items: center;
    gap: 4px;
    width: 100%;
    min-height: 24px;
    padding: 2px 0;
    border: 0;
    background: none;
    color: var(--text-3);
    text-align: left;
    transition: color var(--fast);
  }
  .advanced-head:hover {
    color: var(--text-2);
  }
  .advanced-head .section-title {
    flex: 1;
    margin: 0;
    color: inherit;
  }
  .chevron {
    display: grid;
    transition: transform var(--base) var(--ease-out);
  }
  .chevron.collapsed {
    transform: rotate(-90deg);
  }
  .advanced {
    padding-top: 12px;
  }
  .advanced .section-title {
    margin-top: 20px;
  }
  .small {
    height: 28px;
    padding: 0 10px;
    font-size: 12px;
  }
</style>

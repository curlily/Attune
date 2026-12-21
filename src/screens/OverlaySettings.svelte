<script lang="ts">
  // Settings > Overlay: the small notification drawn over games and other
  // apps when something happens in the session.
  import { fadeOverflow, radioKeys } from "../lib/actions";
  import { fade, fold } from "../lib/motion";
  import {
    api,
    errorText,
    type Corner,
    type OverlayMode,
    type OverlaySettings,
    type ShowWhen,
  } from "../lib/api";
  import { app } from "../lib/app.svelte";

  let error = $state<string | null>(null);
  let overlay = $derived(app.settings?.overlay);
  // The duration while the slider is dragged; saved when it's let go.
  let seconds = $state((app.settings?.overlay.flashMs ?? 3000) / 1000);

  async function change(patch: Partial<OverlaySettings>) {
    if (!overlay) return;
    error = null;
    try {
      app.settings = await api.updateSettings({ overlay: { ...overlay, ...patch } });
    } catch (failure) {
      error = errorText(failure);
    }
  }

  async function test() {
    error = null;
    try {
      await api.testOverlay();
    } catch (failure) {
      error = errorText(failure);
    }
  }

  const MODES: [OverlayMode, string][] = [
    ["flash", "Flash"],
    ["persistent", "Persistent"],
  ];
  const MODE_HINT: Record<OverlayMode, string> = {
    flash: "Shows for a moment when something happens",
    persistent: "Stays up in a session, showing the song between events",
  };

  const SHOW_WHEN: [ShowWhen, string][] = [
    ["fullScreen", "Full screen"],
    ["hidden", "Attune hidden"],
    ["always", "Always"],
  ];
  const SHOW_WHEN_HINT: Record<ShowWhen, string> = {
    fullScreen: "Only while a game or other app is full screen",
    hidden: "Also whenever Attune is in the tray or minimised",
    always: "Over any app, but never over Attune itself",
  };

  const CORNERS: [Corner, string][] = [
    ["topLeft", "Top left"],
    ["topRight", "Top right"],
    ["bottomLeft", "Bottom left"],
    ["bottomRight", "Bottom right"],
  ];

  /** Arrow keys move around the screen outline. */
  function cornerKey(event: KeyboardEvent, corner: Corner) {
    const top = corner.startsWith("top");
    const left = corner.endsWith("Left");
    const at = (t: boolean, l: boolean): Corner =>
      `${t ? "top" : "bottom"}${l ? "Left" : "Right"}` as Corner;
    const moves: Record<string, Corner> = {
      ArrowUp: at(true, left),
      ArrowDown: at(false, left),
      ArrowLeft: at(top, true),
      ArrowRight: at(top, false),
    };
    const to = moves[event.key];
    if (!to) return;
    event.preventDefault();
    void change({ corner: to });
    document.getElementById(`corner-${to}`)?.focus();
  }

  type GroupKey = "playback" | "people" | "sync" | "songs";
  const GROUPS: { key: GroupKey; label: string; hint: string; flashOnly?: boolean }[] = [
    { key: "playback", label: "Playback", hint: "Paused, skipped and queue changes by others" },
    { key: "people", label: "People", hint: "Joined, left and a new host" },
    { key: "sync", label: "Sync", hint: "Catching up, stepped out, out of sync" },
    // Persistent mode shows the song all along.
    { key: "songs", label: "Songs", hint: "The new song's name and cover", flashOnly: true },
  ];
</script>

<div class="settings-page scroll" use:fadeOverflow>
  {#if overlay}
    <div class="group arrive">
    <button
      class="switch-row"
      role="switch"
      aria-checked={overlay.enabled}
      onclick={() => change({ enabled: !overlay.enabled })}
    >
      <span class="switch-text">
        <span class="switch-label">Show overlay</span>
        <span class="switch-hint">A small notification over games and other apps</span>
      </span>
      <span class="switch" class:on={overlay.enabled}><span></span></span>
    </button>
    </div>

    {#if error}<p class="error-text" role="alert" transition:fold>{error}</p>{/if}

    {#if overlay.enabled}
      <div class="parts arrive" style:--i="1" transition:fold={{ duration: 340 }}>
        <section>
          <h2 class="section-title">Mode</h2>
          <div class="segmented" role="radiogroup" aria-label="Mode" use:radioKeys>
            {#each MODES as [value, label]}
              <button role="radio" aria-checked={overlay.mode === value} tabindex={overlay.mode === value ? 0 : -1} onclick={() => change({ mode: value })}>
                {label}
              </button>
            {/each}
          </div>
          {#key overlay.mode}<p class="hint" in:fade={{ duration: 200 }}>{MODE_HINT[overlay.mode]}</p>{/key}

          {#if overlay.mode === "persistent"}
            <div class="dim-row" transition:fold>
              <div class="group">
                <button
                  class="switch-row"
                  role="switch"
                  aria-checked={overlay.dimIdle}
                  onclick={() => change({ dimIdle: !overlay.dimIdle })}
                >
                  <span class="switch-text">
                    <span class="switch-label">Fade the song</span>
                    <span class="switch-hint">Until something happens</span>
                  </span>
                  <span class="switch" class:on={overlay.dimIdle}><span></span></span>
                </button>
              </div>
            </div>
          {/if}
        </section>

        <section>
          <h2 class="section-title">Show when</h2>
          <div class="segmented" role="radiogroup" aria-label="Show when" use:radioKeys>
            {#each SHOW_WHEN as [value, label]}
              <button role="radio" aria-checked={overlay.showWhen === value} tabindex={overlay.showWhen === value ? 0 : -1} onclick={() => change({ showWhen: value })}>
                {label}
              </button>
            {/each}
          </div>
          {#key overlay.showWhen}<p class="hint" in:fade={{ duration: 200 }}>{SHOW_WHEN_HINT[overlay.showWhen]}</p>{/key}
        </section>

        <section>
          <h2 class="section-title">Position and duration</h2>
          <div class="group place">
          <div class="screen-outline" role="radiogroup" aria-label="Position">
            <span class="pip {overlay.corner}" aria-hidden="true"></span>
            {#each CORNERS as [corner, label]}
              <button
                id="corner-{corner}"
                class="corner {corner}"
                role="radio"
                aria-checked={overlay.corner === corner}
                aria-label={label}
                title={label}
                tabindex={overlay.corner === corner ? 0 : -1}
                onclick={() => change({ corner })}
                onkeydown={(event) => cornerKey(event, corner)}
              >
                <span></span>
              </button>
            {/each}
          </div>
          <div class="duration">
            <p>
              <label class="switch-label" for="duration">Duration</label>
              <span class="value">{seconds.toFixed(1)} s</span>
            </p>
            <input
              id="duration"
              type="range"
              min="1"
              max="5"
              step="0.5"
              style:--filled="{((seconds - 1) / 4) * 100}%"
              bind:value={seconds}
              onchange={() => change({ flashMs: Math.round(seconds * 1000) })}
            />
          </div>
          </div>
        </section>

        <section>
          <h2 class="section-title">What to show</h2>
          <div class="group">
            {#each GROUPS.filter((group) => !group.flashOnly || overlay.mode === "flash") as group (group.key)}
              <button
                class="switch-row"
                role="switch"
                aria-checked={overlay[group.key]}
                onclick={() => change({ [group.key]: !overlay[group.key] })}
                transition:fold
              >
                <span class="switch-text">
                  <span class="switch-label">{group.label}</span>
                  <span class="switch-hint">{group.hint}</span>
                </span>
                <span class="switch" class:on={overlay[group.key]}><span></span></span>
              </button>
            {/each}
          </div>
        </section>

        <button class="btn wide" onclick={test}>Show a test notification</button>
      </div>
    {/if}
  {/if}
</div>

<style>
  .parts {
    display: flex;
    flex-direction: column;
    gap: 22px;
  }
  .hint {
    margin: 5px 0 0;
    color: var(--text-3);
    font-size: 11.5px;
  }

  /* The corner beside how long it stays there. */
  .place {
    display: flex;
    align-items: center;
    gap: 20px;
    padding: 14px;
  }
  .group.place > * + * {
    border-top: 0;
  }
  .duration {
    flex: 1;
    min-width: 0;
  }
  .duration p {
    display: flex;
    justify-content: space-between;
    margin: 0;
  }
  .value {
    color: var(--text-2);
    font-variant-numeric: tabular-nums;
  }
  input[type="range"] {
    width: 100%;
    height: 24px;
    margin: 4px 0 0;
    appearance: none;
    background: none;
  }
  input[type="range"]::-webkit-slider-runnable-track {
    height: 4px;
    border-radius: 2px;
    background: linear-gradient(to right, var(--accent) var(--filled), var(--border-field) var(--filled));
  }
  input[type="range"]::-webkit-slider-thumb {
    width: 16px;
    height: 16px;
    margin-top: -6px;
    appearance: none;
    border-radius: 50%;
    background: var(--accent);
  }

  /* A little screen with a pill in each corner: the chosen one is filled. */
  .screen-outline {
    position: relative;
    flex: none;
    width: 96px;
    height: 60px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg);
  }
  .corner {
    position: absolute;
    display: grid;
    place-items: center;
    width: 26px;
    height: 24px;
    padding: 0;
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
  }
  .corner > span {
    width: 14px;
    height: 6px;
    border: 1px solid var(--text-3);
    border-radius: 3px;
    transition:
      background var(--fast),
      border-color var(--fast);
  }
  .corner:hover > span {
    border-color: var(--text-2);
  }
  /* The filled pill glides to the chosen corner. */
  .pip {
    position: absolute;
    top: 11px;
    left: 8px;
    width: 14px;
    height: 6px;
    border-radius: 3px;
    background: var(--accent);
    transition: transform 340ms var(--ease-travel);
    pointer-events: none;
    z-index: 1;
  }
  .pip.topRight,
  .pip.bottomRight {
    --x: 64px;
  }
  .pip.bottomLeft,
  .pip.bottomRight {
    --y: 30px;
  }
  .pip {
    transform: translate(var(--x, 0), var(--y, 0));
  }
  .corner.topLeft {
    top: 2px;
    left: 2px;
  }
  .corner.topRight {
    top: 2px;
    right: 2px;
  }
  .corner.bottomLeft {
    bottom: 2px;
    left: 2px;
  }
  .corner.bottomRight {
    bottom: 2px;
    right: 2px;
  }

  .dim-row {
    padding-top: 12px;
  }
</style>

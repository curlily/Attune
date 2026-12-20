<script lang="ts">
  import { fade, fly } from "./motion";
  import { cubicOut } from "svelte/easing";
  import { app } from "./app.svelte";
  import Icon, { type IconName } from "./Icon.svelte";

  const ICON: Record<string, IconName> = {
    info: "music",
    success: "check",
    warning: "alert",
    error: "alert",
  };
</script>

<!-- One at a time, the latest, clear of the session's buttons. The tiny view
     shows it in its own line. -->
<div class="toasts" aria-live="polite" style:bottom="{app.showSettings ? 10 : app.footerHeight + 10}px">
  {#each app.tiny ? [] : app.toasts.slice(-1) as toast (toast.id)}
    <div
      class="toast {toast.tone}"
      in:fly={{ y: 16, duration: 240, easing: cubicOut }}
      out:fade={{ duration: 140 }}
    >
      <Icon name={ICON[toast.tone]} size={15} />
      <span>{toast.text}</span>
      {#if toast.action}
        <button
          class="btn action"
          onclick={() => {
            toast.action?.run();
            app.dismissToast(toast.id);
          }}>{toast.action.label}</button
        >
      {/if}
      <button class="icon-btn" title="Dismiss" onclick={() => app.dismissToast(toast.id)}>
        <Icon name="x" size={13} label="Dismiss" />
      </button>
    </div>
  {/each}
</div>

<style>
  .toasts {
    position: fixed;
    left: 10px;
    right: 10px;
    display: grid;
    pointer-events: none;
    z-index: 10;
  }

  .toast {
    grid-area: 1 / 1;
    align-self: end;
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 8px 6px 8px 11px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius);
    background: var(--surface-3);
    box-shadow: 0 8px 24px rgb(0 0 0 / 0.35);
    pointer-events: auto;
  }
  .toast span {
    flex: 1;
  }
  .toast .action {
    flex: none;
    height: 26px;
    padding: 0 9px;
    font-size: 12px;
  }
  .toast .icon-btn {
    width: 24px;
    height: 24px;
  }
  .success > :global(svg) {
    color: var(--success);
  }
  .warning > :global(svg) {
    color: var(--warning);
  }
  .error > :global(svg) {
    color: var(--danger);
  }
  .info > :global(svg) {
    color: var(--accent);
  }
</style>

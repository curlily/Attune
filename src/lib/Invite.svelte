<script lang="ts">
  import { app } from "./app.svelte";
  import { collapse } from "./collapse";
  import Icon from "./Icon.svelte";

  // In place of the listeners while you're the only one: how to get others in.
  let { shown = true }: { shown?: boolean } = $props();
</script>

{#if shown && app.code}
  <section transition:collapse>
    <h2 class="section-title">Invite friends</h2>
    <p class="code">{app.code}</p>
    <div class="actions">
      <button class="btn" onclick={() => app.copyCode()}><Icon name="copy" size={14} /> Copy code</button>
      <button class="btn" onclick={() => app.copyLink()}><Icon name="copy" size={14} /> Copy link</button>
    </div>
  </section>
{/if}

<style>
  section {
    flex: none;
    margin-top: 14px;
    padding-top: 12px;
    border-top: 1px solid var(--border);
  }
  .code {
    margin: 4px 0 10px;
    font: 600 28px/1.2 var(--font-mono);
    letter-spacing: 0.18em;
    user-select: text;
  }
  .actions {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
</style>

<script lang="ts">
  import { app } from "./app.svelte";
  import Icon from "./Icon.svelte";
  import Swap from "./Swap.svelte";

  // In place of the listeners while you're the only one: the code, big,
  // and ways to pass it on.
</script>

{#if app.code}
  <section class="card">
    <h2>Just you so far</h2>
    <p class="code" aria-label={app.code}>
      {#each app.code as letter, index}
        <span class="arrive" style:--i={index + 3} aria-hidden="true">{letter}</span>
      {/each}
    </p>
    <div class="actions">
      <button class="btn primary" onclick={() => app.copyLink("card-link")}>
        <Swap value={app.copied === "card-link"}>
          {#if app.copied === "card-link"}<Icon name="check" size={14} /> Copied
          {:else}<Icon name="userPlus" size={14} /> Copy invite link{/if}
        </Swap>
      </button>
      <button class="btn" onclick={() => app.copyCode("card-code")}>
        <Swap value={app.copied === "card-code"}>
          {#if app.copied === "card-code"}<Icon name="check" size={14} /> Copied
          {:else}<Icon name="copy" size={14} /> Code{/if}
        </Swap>
      </button>
    </div>
  </section>
{/if}

<style>
  section {
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding: clamp(16px, 2.2cqi, 22px);
  }
  h2 {
    margin: 0;
    color: var(--text-2);
    font-size: 13px;
    font-weight: 600;
  }
  .code {
    display: flex;
    gap: 0.16em;
    margin: 0;
    font-family: var(--font-display);
    font-size: clamp(32px, 4.4cqi, 46px);
    font-weight: 700;
    line-height: 1;
    user-select: text;
  }
  .actions {
    display: flex;
    gap: 8px;
  }
  .actions .primary {
    flex: 1;
  }
</style>

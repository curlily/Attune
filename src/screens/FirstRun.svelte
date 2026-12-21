<script lang="ts">
  import { api, errorText } from "../lib/api";
  import { app } from "../lib/app.svelte";
  import Logo from "../lib/Logo.svelte";
  import { fold } from "../lib/motion";
  import Swap from "../lib/Swap.svelte";

  let name = $state("");
  let error = $state<string | null>(null);
  let saving = $state(false);

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!name.trim()) {
      error = "Enter a name first.";
      return;
    }
    saving = true;
    try {
      app.settings = await api.updateSettings({ displayName: name });
    } catch (failure) {
      error = errorText(failure);
    } finally {
      saving = false;
    }
  }
</script>

<div class="first-run scroll">
<form onsubmit={save}>
  <!-- It cheers up once you have a name. -->
  <span class="mark arrive"
    ><Logo size={64} background={false} animated pose={name.trim() ? "happy" : "rest"} drag={false} /></span
  >
  <h2 class="display arrive" style:--i="1">Listen together</h2>
  <p class="muted arrive" style:--i="2">
    Attune keeps your music app in step with your friends'. Everyone controls
    playback from their own app.
  </p>

  <div class="arrive" style:--i="3">
  <label class="label" for="name">What should others see you as?</label>
  <!-- svelte-ignore a11y_autofocus -->
  <input
    id="name"
    class="field"
    bind:value={name}
    oninput={() => (error = null)}
    maxlength="32"
    aria-invalid={error !== null}
    aria-describedby="name-error"
    placeholder="Your name"
    autocomplete="off"
    autofocus
  />
  {#if error}<p class="error-text" id="name-error" role="alert" transition:fold>{error}</p>{/if}
  </div>

  <button class="btn primary wide arrive" style:--i="4" type="submit" aria-busy={saving}>
    <Swap value={saving}>{#if saving}<span class="spinner"></span>{:else}Continue{/if}</Swap>
  </button>
</form>
</div>

<style>
  /* One small column in the middle of the window, whatever its size. */
  .first-run {
    height: 100%;
    display: flex;
    flex-direction: column;
    justify-content: safe center;
    align-items: center;
    padding: 28px 20px;
  }
  form {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: 400px;
  }

  .mark {
    margin-bottom: 14px;
    color: var(--text);
  }

  p.muted {
    margin: 10px 0 26px;
  }

  .btn {
    margin-top: 16px;
  }
</style>

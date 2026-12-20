<script lang="ts">
  // Four letter boxes backed by one input, so typing, deleting and pasting
  // all behave like a normal text field.
  const ALLOWED = /[ABCDEFGHJKLMNPQRSTUVWXYZ]/;
  const LENGTH = 4;

  let {
    value = $bindable(""),
    disabled = false,
    describedby,
    invalid = false,
    oninput,
  }: {
    value?: string;
    disabled?: boolean;
    /** ID of the text that says what's wrong. */
    describedby?: string;
    invalid?: boolean;
    /** `dropped`: something typed can't be in a code. */
    oninput?: (dropped: boolean) => void;
  } = $props();

  let focused = $state(false);
  let input: HTMLInputElement;

  function clean(raw: string): string {
    return [...raw.toUpperCase()].filter((char) => ALLOWED.test(char)).join("").slice(0, LENGTH);
  }

  function onInput() {
    const dropped = /[^A-HJ-NP-Z\s-]/i.test(input.value);
    value = clean(input.value);
    input.value = value;
    oninput?.(dropped);
  }

  /** A pasted link, or a message with the code in it: take just the code. */
  function onPaste(event: ClipboardEvent) {
    const text = event.clipboardData?.getData("text") ?? "";
    const code =
      text.match(/(?:\/join\/|[?&]join=)([A-HJ-NP-Z]{4})(?![A-Z0-9])/i)?.[1] ??
      text.match(/\b[A-HJ-NP-Z]{4}\b/)?.[0];
    if (!code) return;
    event.preventDefault();
    value = code.toUpperCase();
    input.value = value;
    oninput?.(false);
  }

  /** Back to the code, so typing replaces it. */
  export function select() {
    input?.focus();
    input?.select();
  }
</script>

<label class="code" class:focused class:disabled>
  <span class="sr-only">Join code</span>
  <input
    bind:this={input}
    {value}
    {disabled}
    oninput={onInput}
    onpaste={onPaste}
    aria-describedby={describedby}
    aria-invalid={invalid}
    onfocus={() => (focused = true)}
    onblur={() => (focused = false)}
    autocomplete="off"
    autocapitalize="characters"
    spellcheck="false"
  />
  {#each Array(LENGTH) as _, index}
    <span
      class="box"
      class:filled={index < value.length}
      class:invalid
      class:active={focused && index === Math.min(value.length, LENGTH - 1)}
    >
      {value[index] ?? ""}
    </span>
  {/each}
</label>

<style>
  .code {
    position: relative;
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 8px;
    cursor: text;
  }
  .code.disabled {
    opacity: 0.6;
  }

  input {
    position: absolute;
    inset: 0;
    opacity: 0;
    width: 100%;
    cursor: text;
  }

  .box {
    display: grid;
    place-items: center;
    height: 46px;
    border: 1px solid var(--border-field);
    border-radius: var(--radius);
    background: var(--surface-1);
    font: 600 20px var(--font-mono);
    transition:
      border-color var(--fast),
      background var(--fast),
      transform var(--base) var(--ease-spring);
  }
  .box.filled {
    background: var(--surface-2);
    transform: translateY(-1px);
  }
  .box.invalid {
    border-color: var(--danger);
  }
  .box.active {
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-tint);
  }
</style>

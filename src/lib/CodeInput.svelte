<script lang="ts">
  // Four letter boxes backed by one input, so typing, deleting and pasting
  // all behave like a normal text field.
  const ALLOWED = /[ABCDEFGHJKLMNPQRSTUVWXYZ]/;
  const LENGTH = 4;

  let {
    value = $bindable(""),
    disabled = false,
    busy = false,
    describedby,
    invalid = false,
    oninput,
  }: {
    value?: string;
    disabled?: boolean;
    /** The code is being tried: its letters bob in turn. */
    busy?: boolean;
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

<label class="code" class:disabled class:busy class:refused={invalid}>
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
      style:--n={index}
    >
      {#key value[index]}<span class="letter">{value[index] ?? ""}</span>{/key}
    </span>
  {/each}
</label>

<style>
  .code {
    position: relative;
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: clamp(6px, 1cqi, 10px);
    cursor: text;
  }
  .code.disabled:not(.busy) {
    opacity: 0.6;
  }
  /* No such session: one short shake of the head. */
  .code.refused {
    animation: refuse 340ms var(--ease-out);
  }
  @keyframes refuse {
    20% {
      transform: translateX(-5px);
    }
    45% {
      transform: translateX(4px);
    }
    70% {
      transform: translateX(-2px);
    }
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
    /* Grows with the window (the page is a size container). */
    min-height: clamp(56px, 8.4cqi, 88px);
    border: 1px solid var(--border-field);
    border-radius: 12px;
    background: var(--surface-1);
    font-family: var(--font-display);
    font-size: clamp(22px, 4cqi, 40px);
    font-weight: 700;
    transition:
      border-color var(--fast),
      background var(--base),
      box-shadow var(--fast),
      transform var(--base) var(--ease-spring);
  }
  .letter {
    animation: land 220ms var(--ease-spring);
  }
  @keyframes land {
    from {
      opacity: 0;
      transform: translateY(6px) scale(0.7);
    }
  }
  .busy .box {
    animation: bob 1.1s calc(var(--n) * 110ms) var(--ease-travel) infinite;
  }
  @keyframes bob {
    0%,
    55%,
    100% {
      transform: translateY(-1px);
    }
    25% {
      transform: translateY(-6px);
    }
  }
  .box.filled {
    border-color: transparent;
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
  @media (prefers-reduced-motion: reduce) {
    .code.refused,
    .letter,
    .busy .box {
      animation: none;
    }
  }
</style>

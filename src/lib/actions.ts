// Small behaviours shared by several screens (Svelte actions).

/** Fades an edge of a scrolling box while there's more content past it
 *  (the `more-above` and `more-below` classes, see app.css). */
export function fadeOverflow(node: HTMLElement) {
  const update = () => {
    node.classList.toggle("more-above", node.scrollTop > 1);
    node.classList.toggle("more-below", node.scrollTop + node.clientHeight < node.scrollHeight - 1);
  };
  const resized = new ResizeObserver(update);
  resized.observe(node);
  const changed = new MutationObserver(update);
  changed.observe(node, { childList: true, subtree: true });
  node.addEventListener("scroll", update, { passive: true });
  update();
  return {
    destroy() {
      resized.disconnect();
      changed.disconnect();
      node.removeEventListener("scroll", update);
    },
  };
}

/** Arrow keys choose the next or previous option of a `radiogroup`. The
 *  options set their own `tabindex`: 0 for the chosen one, else -1. */
export function radioKeys(group: HTMLElement) {
  const onKey = (event: KeyboardEvent) => {
    const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
    if (!step) return;
    const options = [...group.querySelectorAll<HTMLElement>('[role="radio"]')];
    const at = options.indexOf(document.activeElement as HTMLElement);
    if (at < 0) return;
    event.preventDefault();
    const next = options[(at + step + options.length) % options.length];
    next.focus();
    next.click();
  };
  group.addEventListener("keydown", onKey);
  return { destroy: () => group.removeEventListener("keydown", onKey) };
}

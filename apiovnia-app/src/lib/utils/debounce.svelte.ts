/**
 * Debounce a reactive value.
 *
 * `get` is read reactively; the returned object's `.value` lags `get()` by
 * `delayMs`, settling only after the source stops changing. Use it to keep a
 * text input responsive (bind straight to the raw `$state`) while the
 * expensive derived work — a full-list filter, a per-line search scan — runs
 * off the debounced copy instead of on every keystroke.
 *
 * Call this during component init (top level of `<script>`) so its `$effect`
 * binds to the component's lifecycle and the pending timer is cleared on
 * destroy.
 */
export function debounced<T>(get: () => T, delayMs = 180): { readonly value: T } {
  let value = $state(get());

  $effect(() => {
    const next = get();
    // Already settled on this value (e.g. the timer just fired) — nothing to do.
    if (next === value) return;
    const id = setTimeout(() => {
      value = next;
    }, delayMs);
    return () => clearTimeout(id);
  });

  return {
    get value() {
      return value;
    },
  };
}

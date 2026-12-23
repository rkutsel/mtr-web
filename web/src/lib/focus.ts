/**
 * After a failed submit, moves focus to the first field flagged `aria-invalid`
 * so keyboard and screen-reader users land on the problem (and it scrolls into view).
 * Waits a frame so the error state has rendered.
 */
export function focusFirstInvalid(form: HTMLFormElement | null): void {
  if (!form) return;
  requestAnimationFrame(() => {
    const el = form.querySelector<HTMLElement>('[aria-invalid="true"]');
    el?.focus();
  });
}

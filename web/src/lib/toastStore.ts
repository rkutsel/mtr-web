/** Tiny external store for toasts, usable from outside React (query cache callbacks). */

export type ToastKind = "error" | "success" | "info";
export type Toast = { id: number; kind: ToastKind; title: string; message?: string };

type Listener = () => void;

let toasts: readonly Toast[] = [];
let nextId = 1;
const listeners = new Set<Listener>();
const timers = new Map<number, ReturnType<typeof setTimeout>>();

function emit(): void {
  for (const l of listeners) l();
}

export function subscribeToasts(l: Listener): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

export function getToasts(): readonly Toast[] {
  return toasts;
}

export function dismissToast(id: number): void {
  const t = timers.get(id);
  if (t) clearTimeout(t);
  timers.delete(id);
  if (toasts.some((x) => x.id === id)) {
    toasts = toasts.filter((x) => x.id !== id);
    emit();
  }
}

/** Shows a toast. Identical visible toasts are collapsed. Errors stay longer. Returns its id. */
export function pushToast(kind: ToastKind, title: string, message?: string): number {
  const dup = toasts.find((t) => t.kind === kind && t.title === title && t.message === message);
  if (dup) return dup.id;
  const id = nextId++;
  toasts = [...toasts.slice(-4), { id, kind, title, message }];
  timers.set(
    id,
    setTimeout(() => dismissToast(id), kind === "error" ? 8000 : 4000),
  );
  emit();
  return id;
}

export const toast = {
  error: (title: string, message?: string) => pushToast("error", title, message),
  success: (title: string, message?: string) => pushToast("success", title, message),
  info: (title: string, message?: string) => pushToast("info", title, message),
};

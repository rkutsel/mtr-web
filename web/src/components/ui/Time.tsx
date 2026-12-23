import { useEffect, useState } from "react";
import { EMPTY, formatAbsolute, formatRelative } from "../../lib/format";

/** Shared ticker so many `<Time>` elements re-render on one timer. */
let tick = 0;
const listeners = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | null = null;

function subscribe(fn: () => void): () => void {
  listeners.add(fn);
  timer ??= setInterval(() => {
    tick += 1;
    for (const l of listeners) l();
  }, 30_000);
  return () => {
    listeners.delete(fn);
    if (listeners.size === 0 && timer) {
      clearInterval(timer);
      timer = null;
    }
  };
}

function useNowTick(): number {
  const [value, setValue] = useState(tick);
  useEffect(() => subscribe(() => setValue(tick)), []);
  return value;
}

/** Relative time ("3 min ago") with the absolute timestamp on hover and in the `datetime` attribute. */
export function Time({ iso, className }: { iso: string | null | undefined; className?: string }) {
  useNowTick();
  if (!iso) return <span className={className}>{EMPTY}</span>;
  return (
    <time dateTime={iso} title={formatAbsolute(iso)} className={className}>
      {formatRelative(iso)}
    </time>
  );
}

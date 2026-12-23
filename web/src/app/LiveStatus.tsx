import { useLastLiveAt, useLiveStatus, type LiveStatus } from "../api/events";
import { cx } from "../components/ui/cx";

const META: Record<LiveStatus, { text: string; dot: string; hint: string }> = {
  live: { text: "live", dot: "bg-ok", hint: "Changes from the server are applied to this page as they happen." },
  connecting: { text: "connecting", dot: "bg-warn", hint: "Opening the connection that delivers live changes." },
  reconnecting: {
    text: "reconnecting",
    dot: "bg-warn",
    hint: "The connection that delivers live changes was lost and is being retried. Data on screen may be out of date.",
  },
  offline: {
    text: "offline",
    dot: "bg-bad",
    hint: "The server cannot be reached. Data on screen may be out of date; it refreshes when the connection returns.",
  },
};

/** Local wall-clock time as HH:MM. */
export function formatClock(ms: number): string {
  return new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
}

/** The one place the live-update connection state is shown: "Updates: live" in the header. */
export function LiveIndicator() {
  const status = useLiveStatus();
  const meta = META[status];
  return (
    <span
      className="inline-flex items-center gap-1.5 text-xs text-muted"
      role="status"
      title={meta.hint}
      data-testid="live-status"
      data-status={status}
    >
      <span aria-hidden="true" className={cx("size-2 rounded-full", meta.dot)} />
      Updates: {meta.text}
    </span>
  );
}

/** Thin strip on every page while updates are not flowing, so stale numbers are not mistaken for current ones. */
export function UpdatesBanner() {
  const status = useLiveStatus();
  const since = useLastLiveAt();
  if (status !== "reconnecting" && status !== "offline") return null;
  return (
    <div data-testid="updates-banner" className="shrink-0 border-b border-line bg-warn-soft px-4 py-1 text-center text-xs text-fg md:px-6">
      Updates paused, showing data from {formatClock(since)}
    </div>
  );
}

import type { SeriesPoint } from "../api/types";
import { formatMs, formatPct, EMPTY } from "../lib/format";
import { lossLevel } from "../lib/mtr";
import { Skeleton } from "./ui/Skeleton";
import { cx } from "./ui/cx";

type Latest = { data: SeriesPoint | null | undefined; isPending: boolean; isError: boolean };

/** Last average RTT of a series query, with loading and "no data" states. */
export function LatestRtt({ latest }: { latest: Latest }) {
  if (latest.isPending) return <Skeleton className="ml-auto h-4 w-14" />;
  if (latest.isError) return <span className="text-faint" title="Could not load">{EMPTY}</span>;
  return <span className="tnum">{latest.data ? formatMs(latest.data.rtt_avg_ms) : EMPTY}</span>;
}

/** Last loss percentage, coloured by severity. */
export function LatestLoss({ latest }: { latest: Latest }) {
  if (latest.isPending) return <Skeleton className="ml-auto h-4 w-10" />;
  if (latest.isError || !latest.data) return <span className="text-faint">{EMPTY}</span>;
  const level = lossLevel(latest.data.loss_pct);
  return <span className={cx("tnum", level === "bad" && "text-bad", level === "warn" && "text-warn")}>{formatPct(latest.data.loss_pct)}</span>;
}

import { compactHops, type ChangeDetail, type DiffHop } from "../lib/changes";
import { shortHash } from "../lib/format";
import { cx } from "./ui/cx";

const CHIP: Record<DiffHop["state"], string> = {
  same: "bg-surface-3 text-muted",
  removed: "bg-bad-soft text-bad line-through decoration-1",
  added: "bg-ok-soft text-ok",
};

const STATE_WORD: Record<DiffHop["state"], string | null> = { same: null, removed: "removed ", added: "added " };

/** One ASN. Removed and added chips say so in text as well as colour. */
export function AsChip({ hop }: { hop: DiffHop }) {
  return (
    <span className={cx("mono inline-flex items-center rounded px-1.5 py-0.5 text-[11px] leading-4", CHIP[hop.state])} data-state={hop.state}>
      {STATE_WORD[hop.state] ? <span className="sr-only">{STATE_WORD[hop.state]}</span> : null}AS{hop.asn}
    </span>
  );
}

function ChipRow({ label, hops, prefix, suffix, keep }: { label: string; hops: DiffHop[]; prefix: number; suffix: number; keep: number | null }) {
  const items = keep === null ? hops.map((hop) => ({ type: "hop" as const, hop })) : compactHops(hops, prefix, suffix, keep);
  return (
    <div className="flex items-baseline gap-2">
      <span className="w-11 shrink-0 text-muted">{label}</span>
      <span className="flex min-w-0 flex-wrap items-center gap-1" data-testid={`as-${label.toLowerCase()}`}>
        {items.map((it, i) =>
          it.type === "hop" ? (
            <AsChip key={i} hop={it.hop} />
          ) : (
            <span key={i} className="text-faint" title={`${it.count} identical hop${it.count === 1 ? "" : "s"}`}>
              <span aria-hidden="true">…</span>
              <span className="sr-only">{it.count} identical hops</span>
            </span>
          ),
        )}
      </span>
    </div>
  );
}

/**
 * Renders a structured change description. AS-path changes become two rows of chips
 * (Before / After) with the differing ASNs coloured; with `compact` the identical start
 * and end of the path are elided but the difference is always shown in full.
 */
export function ChangeDetailView({ detail, compact = false, maxRows = 6, className }: { detail: ChangeDetail; compact?: boolean; maxRows?: number; className?: string }) {
  if (detail.kind === "text") return <span className={cx("tnum block text-xs", className)}>{detail.text}</span>;

  if (detail.kind === "diff") {
    const keep = compact ? 1 : null;
    return (
      <div className={cx("mt-0.5 space-y-1 text-xs", className)} data-testid="as-diff">
        <ChipRow label="Before" hops={detail.before} prefix={detail.prefix} suffix={detail.suffix} keep={keep} />
        <ChipRow label="After" hops={detail.after} prefix={detail.prefix} suffix={detail.suffix} keep={keep} />
      </div>
    );
  }

  const rows = detail.rows.slice(0, maxRows);
  const more = detail.rows.length - rows.length;
  const hasAddrs = rows.some((r) => r.from !== null || r.to !== null);
  const fmt = (addrs: string[] | null) => (addrs === null ? "?" : addrs.length === 0 ? "*" : addrs.join(", "));
  return (
    <div className={cx("mt-0.5 space-y-0.5 text-xs", className)} data-testid="ttl-diff">
      {rows.map((r) => (
        <div key={r.ttl} className="flex flex-wrap items-baseline gap-x-2" data-testid="ttl-row">
          <span className="w-11 shrink-0 text-muted">TTL {r.ttl}</span>
          {hasAddrs ? (
            <span className="mono min-w-0 break-all">
              {fmt(r.from)} <span aria-hidden="true">&rarr;</span>
              <span className="sr-only">to</span> {fmt(r.to)}
            </span>
          ) : (
            <span className="mono text-muted">
              {shortHash(detail.fromHash)} <span aria-hidden="true">&rarr;</span>
              <span className="sr-only">to</span> {shortHash(detail.toHash)}
            </span>
          )}
        </div>
      ))}
      {more > 0 ? <div className="text-muted">+{more} more TTL{more === 1 ? "" : "s"}</div> : null}
    </div>
  );
}

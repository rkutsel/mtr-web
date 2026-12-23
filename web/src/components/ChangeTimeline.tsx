import { useMemo } from "react";
import type { PathInfo, RouteChange } from "../api/types";
import { KIND_META, UNREACHABLE_HINT, chainLabel, chainOf, describeChange, flapSummary, groupChanges, pathLookup, stepChange, type ChangeItem, type PathLookup } from "../lib/changes";
import { ChangeDetailView } from "./ChangeDetailView";
import { formatAbsolute, shortHash } from "../lib/format";
import { Badge, KindDot } from "./ui/Badge";
import { IconButton } from "./ui/Button";
import { cx } from "./ui/cx";
import { Icon } from "./ui/Icon";
import { Time } from "./ui/Time";
import { EmptyState } from "./ui/States";

type Props = {
  changes: readonly RouteChange[];
  selectedId: string | null;
  onSelect: (id: string) => void;
  /** Path details of this agent and target, used to show hop addresses and AS chains. */
  paths?: readonly PathInfo[];
};

/**
 * RIPE-Atlas style timeline of route changes: newest first, colour-coded by
 * kind, with runs of flapping collapsed into one expandable row. The header
 * has prev/next buttons for stepping through changes in chronological order.
 */
export function ChangeTimeline({ changes, selectedId, onSelect, paths }: Props) {
  const items = useMemo(() => groupChanges(changes), [changes]);
  const lookup = useMemo(() => pathLookup(paths), [paths]);
  const selectedIndex = useMemo(() => {
    const asc = [...changes].sort((a, b) => Date.parse(a.at) - Date.parse(b.at) || a.id.localeCompare(b.id));
    return asc.findIndex((c) => c.id === selectedId);
  }, [changes, selectedId]);

  if (changes.length === 0) {
    return (
      <EmptyState icon="changes" title="No route changes in this range">
        The path has been stable. Pick a longer range to look further back.
      </EmptyState>
    );
  }

  const step = (dir: "prev" | "next") => {
    const target = stepChange(changes, selectedId, dir);
    if (target) onSelect(target.id);
  };

  return (
    <div>
      <div className="flex items-center justify-between gap-2 border-b border-line px-4 py-2">
        <p className="tnum text-xs text-muted" aria-live="polite" data-testid="timeline-position">
          {selectedIndex >= 0 ? `Change ${selectedIndex + 1} of ${changes.length}` : `${changes.length} changes`}
        </p>
        <div className="flex items-center gap-1">
          <IconButton label="Previous change (older)" icon="chevronLeft" onClick={() => step("prev")} disabled={selectedIndex === 0} />
          <IconButton label="Next change (newer)" icon="chevronRight" onClick={() => step("next")} disabled={selectedIndex === changes.length - 1} />
        </div>
      </div>
      <ol className="relative max-h-[420px] overflow-y-auto py-2" aria-label="Route changes, newest first">
        {items.map((item) => (
          <TimelineItem key={item.id} item={item} selectedId={selectedId} onSelect={onSelect} lookup={lookup} />
        ))}
      </ol>
    </div>
  );
}

function TimelineItem({ item, selectedId, onSelect, lookup }: { item: ChangeItem; selectedId: string | null; onSelect: (id: string) => void; lookup: PathLookup }) {
  if (item.type === "single") {
    return (
      <li>
        <ChangeRow change={item.change} selected={item.change.id === selectedId} onSelect={onSelect} lookup={lookup} />
      </li>
    );
  }
  const expanded = item.changes.some((c) => c.id === selectedId);
  const flap = flapSummary(item);
  return (
    <li>
      <details open={expanded || undefined} className="group">
        <summary className="flex cursor-pointer list-none items-center gap-3 px-4 py-2 hover:bg-surface-2 [&::-webkit-details-marker]:hidden">
          <KindDot cssVar={KIND_META[item.first.kind].cssVar} />
          <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
            <Badge tone="warn">
              <Icon name="flap" size={12} /> Flapping
            </Badge>
            <span className="text-sm font-medium" data-testid="flap-title">
              {flap ? (
                <>
                  <span className="mono">{shortHash(flap.a)}</span> <span aria-hidden="true">&#8644;</span>
                  <span className="sr-only">and</span> <span className="mono">{shortHash(flap.b)}</span>
                </>
              ) : (
                "Path changes"
              )}
              {" · "}
              {item.changes.length} flips
            </span>
            <span className="text-xs text-muted">
              <Time iso={item.first.at} /> to <Time iso={item.last.at} />
            </span>
            {flap ? <FlapChains a={flap.a} b={flap.b} lookup={lookup} /> : null}
          </span>
          <Icon name="chevronRight" size={14} className="text-muted transition-transform group-open:rotate-90" />
        </summary>
        <ol className="ml-4 border-l border-line">
          {[...item.changes].reverse().map((c) => (
            <li key={c.id}>
              <ChangeRow change={c} selected={c.id === selectedId} onSelect={onSelect} lookup={lookup} />
            </li>
          ))}
        </ol>
      </details>
    </li>
  );
}

/** The two AS chains a flapping route alternates between. Identical chains mean only hop addresses differ. */
function FlapChains({ a, b, lookup }: { a: string; b: string; lookup: PathLookup }) {
  const ca = chainOf(lookup, a);
  const cb = chainOf(lookup, b);
  if (!ca || !cb) return null;
  const same = chainLabel(ca) === chainLabel(cb);
  return (
    <span className="basis-full space-y-0.5 text-xs text-muted" data-testid="flap-chains">
      <span className="mono block break-all">
        <span className="font-sans font-medium text-fg">A</span> {chainLabel(ca)}
      </span>
      {same ? (
        <span className="block">B: same AS path, different hops</span>
      ) : (
        <span className="mono block break-all">
          <span className="font-sans font-medium text-fg">B</span> {chainLabel(cb)}
        </span>
      )}
    </span>
  );
}

function ChangeRow({ change, selected, onSelect, lookup }: { change: RouteChange; selected: boolean; onSelect: (id: string) => void; lookup: PathLookup }) {
  const meta = KIND_META[change.kind];
  const desc = describeChange(change, lookup);
  return (
    <button
      type="button"
      onClick={() => onSelect(change.id)}
      aria-current={selected ? "true" : undefined}
      data-testid="timeline-change"
      className={cx(
        "flex w-full items-start gap-3 px-4 py-2 text-left transition-colors hover:bg-surface-2",
        selected && "bg-accent-soft hover:bg-accent-soft",
      )}
    >
      <span className="mt-1.5">
        <KindDot cssVar={meta.cssVar} />
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
          <span className="text-sm font-medium" title={change.kind === "unreachable" ? UNREACHABLE_HINT : undefined}>
            {meta.label}
          </span>
          {change.flapping ? <Badge tone="warn">Flapping</Badge> : null}
          <span className="text-xs text-muted" title={formatAbsolute(change.at)}>
            <Time iso={change.at} />
          </span>
        </span>
        {desc.detail ? <ChangeDetailView detail={desc.detail} compact className="text-muted" /> : <span className="block text-[13px] text-muted">{desc.title}</span>}
        {change.from_path_hash || change.to_path_hash ? (
          <span className="mono mt-0.5 block text-xs text-faint">
            {shortHash(change.from_path_hash)} → {shortHash(change.to_path_hash)}
          </span>
        ) : null}
      </span>
    </button>
  );
}

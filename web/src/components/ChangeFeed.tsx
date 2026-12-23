import { Link } from "react-router";
import type { RouteChange } from "../api/types";
import { changeHref, describeChange, KIND_META, UNREACHABLE_HINT } from "../lib/changes";
import { ChangeDetailView } from "./ChangeDetailView";
import { Badge, KindDot } from "./ui/Badge";
import { Icon } from "./ui/Icon";
import { Time } from "./ui/Time";

/**
 * Compact list of route changes (newest first as given): kind, agent and target,
 * a one-line description and the time. Each row links to the path view.
 */
export function ChangeFeed({ changes, label }: { changes: readonly RouteChange[]; label: string }) {
  return (
    <ul aria-label={label} className="divide-y divide-line" data-testid="change-feed">
      {changes.map((c) => {
        const meta = KIND_META[c.kind];
        const { title, detail } = describeChange(c);
        return (
          <li key={c.id}>
            <Link to={changeHref(c)} className="flex min-w-0 items-start gap-3 px-4 py-3 hover:bg-surface-2">
              <span className="mt-1.5 shrink-0">
                <KindDot cssVar={meta.cssVar} />
              </span>
              <div className="min-w-0 flex-1">
                <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
                  <span className="min-w-0 break-words text-sm font-medium" title={c.kind === "unreachable" ? UNREACHABLE_HINT : undefined}>
                    {title}
                  </span>
                  {c.flapping ? (
                    <Badge tone="warn" title="This path has been changing repeatedly">
                      <Icon name="flap" size={12} />
                      Flapping
                    </Badge>
                  ) : null}
                </span>
                <span className="block truncate text-[13px] text-muted">
                  {c.agent_name} <span aria-hidden="true">to</span> <span className="mono">{c.target_name}</span>
                </span>
                {detail ? <ChangeDetailView detail={detail} compact className="text-faint" /> : null}
              </div>
              <Time iso={c.at} className="shrink-0 pt-0.5 text-xs text-muted" />
            </Link>
          </li>
        );
      })}
    </ul>
  );
}

import { useMemo, useState, type FormEvent } from "react";
import { useSearchParams } from "react-router";
import { useAudit, useCan } from "../api/hooks";
import { Button } from "../components/ui/Button";
import { Card } from "../components/ui/Card";
import { FilterSelect } from "../components/ui/Fields";
import { PageHeader } from "../components/ui/PageHeader";
import { SkeletonRows } from "../components/ui/Skeleton";
import { EmptyState, ErrorState } from "../components/ui/States";
import { TableWrap, Td, Th, Tr } from "../components/ui/Table";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { ACTIONS, ACTION_LABELS, actionLabel, detailLines, isAuditAction } from "../lib/audit";
import { formatAbsolute } from "../lib/format";
import { RANGES, isRangeKey, rangeSince } from "../lib/series";

/** Who did what, newest first, with filters kept in the URL. Admins only. */
export function AuditPage() {
  useDocumentTitle("Audit log");
  const canView = useCan("admin");
  const [params, setParams] = useSearchParams();
  const q = params.get("q") ?? "";
  const actionParam = params.get("action");
  const action = isAuditAction(actionParam) ? actionParam : undefined;
  const rangeParam = params.get("range");
  const range = isRangeKey(rangeParam) ? rangeParam : undefined;
  // Part of the query key: recomputed only when the range changes.
  const since = useMemo(() => (range ? rangeSince(range) : undefined), [range]);
  const audit = useAudit({ q: q || undefined, action, since }, canView);
  const rows = audit.data?.pages.flatMap((p) => p.entries) ?? [];
  const filtered = q !== "" || action !== undefined || range !== undefined;

  // What is typed, until it is submitted. Follows the URL when that changes.
  const [typed, setTyped] = useState({ from: q, text: q });
  const text = typed.from === q ? typed.text : q;

  function setParam(key: string, value: string) {
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        if (value === "") next.delete(key);
        else next.set(key, value);
        return next;
      },
      { replace: true },
    );
  }
  function search(e: FormEvent) {
    e.preventDefault();
    setParam("q", text.trim());
  }
  function clear() {
    setTyped({ from: "", text: "" });
    setParams({}, { replace: true });
  }

  if (!canView) {
    return (
      <>
        <PageHeader title="Audit log" />
        <Card>
          <EmptyState icon="audit" title="Only admins can see the audit log">
            Ask an admin if you need something from it.
          </EmptyState>
        </Card>
      </>
    );
  }

  return (
    <>
      <PageHeader title="Audit log" subtitle="Sign-ins and changes to users, tokens, agents and targets. Entries are kept for one year." />

      <form onSubmit={search} className="mb-4 flex flex-wrap items-center gap-2" role="search" aria-label="Filter the audit log">
        <input
          type="search"
          aria-label="Name"
          placeholder="User, agent, target or token"
          value={text}
          onChange={(e) => setTyped({ from: q, text: e.target.value })}
          className="h-8 w-60 rounded-md border border-line-strong bg-surface px-3 text-[13px] text-fg placeholder:text-faint hover:border-faint"
        />
        <Button size="sm" type="submit">
          Search
        </Button>
        <FilterSelect label="Action" value={action ?? ""} onChange={(e) => setParam("action", e.target.value)}>
          <option value="">All actions</option>
          {ACTIONS.map((a) => (
            <option key={a} value={a}>
              {ACTION_LABELS[a]}
            </option>
          ))}
        </FilterSelect>
        <FilterSelect label="Time range" value={range ?? ""} onChange={(e) => setParam("range", e.target.value)}>
          <option value="">Any time</option>
          {RANGES.map((r) => (
            <option key={r.key} value={r.key}>
              Last {r.label}
            </option>
          ))}
        </FilterSelect>
        {filtered ? (
          <Button size="sm" variant="ghost" onClick={clear}>
            Clear filters
          </Button>
        ) : null}
        <Button size="sm" icon="refresh" className="ml-auto" loading={audit.isRefetching} onClick={() => void audit.refetch()}>
          Refresh
        </Button>
      </form>

      <Card aria-label="Audit log">
        {audit.isPending ? (
          <div className="p-4">
            <SkeletonRows rows={6} />
          </div>
        ) : audit.isError && rows.length === 0 ? (
          <ErrorState error={audit.error} onRetry={() => void audit.refetch()} />
        ) : rows.length === 0 ? (
          <EmptyState icon="audit" title={filtered ? "No entries match these filters" : "No entries yet"}>
            {filtered ? "Try a longer time range or fewer filters." : "Sign-ins and changes will show up here."}
          </EmptyState>
        ) : (
          <TableWrap label="Audit log">
            <thead>
              <tr>
                <Th>When</Th>
                <Th>Who</Th>
                <Th>Action</Th>
                <Th>What</Th>
                <Th>Details</Th>
                <Th>Address</Th>
              </tr>
            </thead>
            <tbody>
              {rows.map((e) => (
                <Tr key={e.id} className="hover:bg-surface-2" data-testid="audit-row">
                  <Td className="tnum whitespace-nowrap">
                    <time dateTime={e.at}>{formatAbsolute(e.at)}</time>
                  </Td>
                  <Td className={e.actor_id ? "font-medium" : "text-muted"}>{e.actor}</Td>
                  <Td className="whitespace-nowrap">{actionLabel(e.action)}</Td>
                  <Td className="break-words">{e.subject}</Td>
                  <Td className="text-[13px] text-muted">
                    {detailLines(e.details).map((line) => (
                      <span key={line} className="block break-words">
                        {line}
                      </span>
                    ))}
                  </Td>
                  <Td className="mono text-[13px] whitespace-nowrap text-muted">{e.ip}</Td>
                </Tr>
              ))}
            </tbody>
          </TableWrap>
        )}
        {audit.hasNextPage ? (
          <div className="flex justify-center border-t border-line p-3">
            <Button size="sm" loading={audit.isFetchingNextPage} onClick={() => void audit.fetchNextPage()}>
              Show older entries
            </Button>
          </div>
        ) : null}
      </Card>
    </>
  );
}

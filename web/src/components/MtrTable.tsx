import { Fragment, useId, useMemo, useState } from "react";
import type { HopStat } from "../api/types";
import { useMediaQuery, MD_UP } from "../hooks/useMediaQuery";
import { formatAsn, LOW_SAMPLE_TITLE } from "../lib/format";
import { lossLevel, mtrCells, mtrDecimals, toMtrRows, type MtrCells, type MtrColumn, type MtrRow } from "../lib/mtr";
import { cx } from "./ui/cx";
import { Icon } from "./ui/Icon";
import { TableWrap, Td, Th, Tr } from "./ui/Table";

type Props = {
  hops: readonly HopStat[];
  label: string;
  /** Show a pulse on the last row while a session is still running. */
  running?: boolean;
};

type Decimals = Record<MtrColumn, 1 | 2>;

const LOSS_CLASS = { ok: "text-ok", warn: "text-warn", bad: "text-bad font-semibold" } as const;

/** The host, its address and the share of replies of one row. */
function HostCell({ row }: { row: MtrRow }) {
  if (!row.addr) return <span className="text-muted">??? (no reply)</span>;
  return (
    <div className="flex min-w-0 flex-col">
      <span className="mono truncate" title={row.addr.hostname || row.addr.ip}>
        {row.addr.hostname || row.addr.ip}
      </span>
      {row.addr.hostname ? <span className="mono text-xs text-muted">{row.addr.ip}</span> : null}
      {row.share !== null ? <span className="text-xs text-muted">{Math.round(row.share * 100)}% of replies</span> : null}
    </div>
  );
}

/** A latency cell: empty, a number, or a dash that explains itself when the sample is too small. */
function LatencyTd({ value, lowSample }: { value: string; lowSample: boolean }) {
  return (
    <Td className="tnum text-right" title={lowSample ? LOW_SAMPLE_TITLE : undefined}>
      {value}
    </Td>
  );
}

function WideTable({ rows, decimals, label, running }: { rows: readonly MtrRow[]; decimals: Decimals; label: string; running: boolean }) {
  return (
    <TableWrap label={label}>
      <thead>
        <tr>
          <Th className="w-10 text-right">#</Th>
          <Th>Host</Th>
          <Th>ASN</Th>
          <Th className="text-right">Loss%</Th>
          <Th className="text-right">Snt</Th>
          <Th className="text-right">Last (ms)</Th>
          <Th className="text-right">Avg (ms)</Th>
          <Th className="text-right">Best (ms)</Th>
          <Th className="text-right">Wrst (ms)</Th>
          <Th className="text-right">StDev (ms)</Th>
        </tr>
      </thead>
      <tbody data-testid="mtr-rows" aria-busy={running || undefined}>
        {rows.map((row) => {
          const c = mtrCells(row, decimals);
          return (
            <Tr key={row.key}>
              <Td className="tnum text-right text-muted">{row.primary ? row.ttl : ""}</Td>
              <Td className="max-w-[28rem]">
                <HostCell row={row} />
              </Td>
              <Td className="mono whitespace-nowrap text-muted">{row.addr ? formatAsn(row.addr.asn) : ""}</Td>
              <Td className={cx("tnum text-right", row.primary && LOSS_CLASS[lossLevel(row.stat.loss_pct)])}>{c.loss}</Td>
              <Td className="tnum text-right">{c.sent}</Td>
              <LatencyTd value={c.last} lowSample={false} />
              <LatencyTd value={c.avg} lowSample={c.lowSample} />
              <LatencyTd value={c.best} lowSample={c.lowSample} />
              <LatencyTd value={c.worst} lowSample={c.lowSample} />
              <LatencyTd value={c.stdev} lowSample={c.lowSample} />
            </Tr>
          );
        })}
        {rows.length === 0 ? <EmptyRow colSpan={10} /> : null}
      </tbody>
    </TableWrap>
  );
}

function EmptyRow({ colSpan }: { colSpan: number }) {
  return (
    <Tr>
      <Td colSpan={colSpan} className="py-8 text-center text-muted">
        Waiting for the first round of replies...
      </Td>
    </Tr>
  );
}

/** What a hop's expander reveals on a phone: everything the compact row leaves out. */
function Details({ row, cells, id }: { row: MtrRow; cells: MtrCells; id: string }) {
  const items: [string, string][] = [
    ["ASN", row.addr ? formatAsn(row.addr.asn) : "–"],
    ["Sent", cells.sent],
    ["Best (ms)", cells.best || "–"],
    ["Worst (ms)", cells.worst || "–"],
    ["StDev (ms)", cells.stdev || "–"],
  ];
  return (
    <dl id={id} className="grid grid-cols-3 gap-x-4 gap-y-1 text-xs" title={cells.lowSample ? LOW_SAMPLE_TITLE : undefined}>
      {items.map(([k, v]) => (
        <div key={k}>
          <dt className="text-muted">{k}</dt>
          <dd className="tnum mono">{v}</dd>
        </div>
      ))}
    </dl>
  );
}

/**
 * Phone layout: LOSS, AVG and LAST lead each hop, the host sits on a second line and the
 * rest (ASN, sent, best, worst, stdev) opens from a per-hop expander, so nothing scrolls sideways.
 */
function CompactTable({ rows, decimals, label, running }: { rows: readonly MtrRow[]; decimals: Decimals; label: string; running: boolean }) {
  const [open, setOpen] = useState<ReadonlySet<number>>(new Set());
  const baseId = useId();
  const toggle = (ttl: number) =>
    setOpen((cur) => {
      const next = new Set(cur);
      if (!next.delete(ttl)) next.add(ttl);
      return next;
    });
  return (
    <TableWrap label={label}>
      <thead>
        <tr>
          <Th className="w-8 text-right">#</Th>
          <Th className="text-right">Loss%</Th>
          <Th className="text-right">Avg (ms)</Th>
          <Th className="text-right">Last (ms)</Th>
          <Th className="w-10">
            <span className="sr-only">Details</span>
          </Th>
        </tr>
      </thead>
      <tbody data-testid="mtr-rows" aria-busy={running || undefined}>
        {rows.map((row) => {
          const c = mtrCells(row, decimals);
          const expanded = open.has(row.ttl);
          const detailsId = `${baseId}-${row.ttl}`;
          return (
            <Fragment key={row.key}>
              {row.primary ? (
                <Tr className="[&>td]:border-b-0 [&>td]:pb-0.5">
                  <Td className="tnum text-right text-muted">{row.ttl}</Td>
                  <Td className={cx("tnum text-right", LOSS_CLASS[lossLevel(row.stat.loss_pct)])}>{c.loss}</Td>
                  <LatencyTd value={c.avg} lowSample={c.lowSample} />
                  <LatencyTd value={c.last} lowSample={false} />
                  <Td className="text-right">
                    <button
                      type="button"
                      className="inline-flex size-7 items-center justify-center rounded-md text-muted hover:bg-surface-2 hover:text-fg"
                      aria-expanded={expanded}
                      aria-controls={detailsId}
                      aria-label={`${expanded ? "Hide" : "Show"} details for hop ${row.ttl}`}
                      onClick={() => toggle(row.ttl)}
                    >
                      <Icon name="chevron" size={16} className={cx("transition-transform", expanded && "rotate-180")} />
                    </button>
                  </Td>
                </Tr>
              ) : null}
              <Tr>
                <Td colSpan={5} className="max-w-0 pt-0.5 pl-10">
                  <HostCell row={row} />
                  {row.primary && expanded ? (
                    <div className="mt-2">
                      <Details row={row} cells={c} id={detailsId} />
                    </div>
                  ) : null}
                </Td>
              </Tr>
            </Fragment>
          );
        })}
        {rows.length === 0 ? <EmptyRow colSpan={5} /> : null}
      </tbody>
    </TableWrap>
  );
}

/** mtr-style table: one row per answering address (several for load-balanced hops). */
export function MtrTable({ hops, label, running = false }: Props) {
  const wide = useMediaQuery(MD_UP, true);
  const rows = useMemo(() => toMtrRows(hops), [hops]);
  const decimals = useMemo(() => mtrDecimals(rows), [rows]);
  return wide ? (
    <WideTable rows={rows} decimals={decimals} label={label} running={running} />
  ) : (
    <CompactTable rows={rows} decimals={decimals} label={label} running={running} />
  );
}

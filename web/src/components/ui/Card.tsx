import type { ReactNode } from "react";
import { Link } from "react-router";
import { cx } from "./cx";

export function Card({ children, className, as: Tag = "section", ...rest }: { children: ReactNode; className?: string; as?: "section" | "div" | "article"; "aria-label"?: string; "aria-labelledby"?: string }) {
  return (
    <Tag className={cx("min-w-0 rounded-lg border border-line bg-surface shadow-card", className)} {...rest}>
      {children}
    </Tag>
  );
}

export function CardHeader({ title, children, id }: { title: ReactNode; children?: ReactNode; id?: string }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-3">
      <h2 id={id} className="text-sm font-semibold">
        {title}
      </h2>
      {children ? <div className="flex flex-wrap items-center gap-2">{children}</div> : null}
    </div>
  );
}

/** Large number with a caption, for KPI tiles. With `to` the whole tile is a link to a filtered list. */
export function Stat({ label, value, sub, tone, to }: { label: string; value: ReactNode; sub?: ReactNode; tone?: "ok" | "warn" | "bad"; to?: string }) {
  const body = (
    <>
      <div className="text-xs font-medium tracking-wide text-muted uppercase">{label}</div>
      <div className={cx("tnum mt-1 text-2xl font-semibold", tone === "ok" && "text-ok", tone === "warn" && "text-warn", tone === "bad" && "text-bad")}>{value}</div>
      {sub ? <div className="mt-0.5 text-xs text-muted">{sub}</div> : null}
    </>
  );
  if (to) {
    return (
      <Card as="div" className="transition-colors hover:bg-surface-2">
        <Link to={to} className="block rounded-lg px-4 py-3">
          {body}
        </Link>
      </Card>
    );
  }
  return (
    <Card as="div" className="px-4 py-3">
      {body}
    </Card>
  );
}

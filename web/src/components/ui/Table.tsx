import type { ComponentProps, ReactNode, TdHTMLAttributes, ThHTMLAttributes } from "react";
import { cx } from "./cx";

/**
 * Horizontally scrollable table wrapper so wide tables never break the page layout.
 * `relative` makes it the containing block for `sr-only` (absolutely positioned) text
 * inside cells, which would otherwise extend the page's scrollable width.
 */
export function TableWrap({ children, label, className }: { children: ReactNode; label: string; className?: string }) {
  return (
    <div className={cx("relative overflow-x-auto", className)} role="region" aria-label={label} tabIndex={0}>
      <table className="w-full border-collapse text-left text-sm">{children}</table>
    </div>
  );
}

export function Th({ className, ...rest }: ThHTMLAttributes<HTMLTableCellElement>) {
  return <th scope="col" className={cx("border-b border-line bg-surface-2 px-3 py-2 text-xs font-semibold tracking-wide whitespace-nowrap text-muted uppercase", className)} {...rest} />;
}

export function Td({ className, ...rest }: TdHTMLAttributes<HTMLTableCellElement>) {
  return <td className={cx("border-b border-line px-3 py-2.5 align-middle max-sm:whitespace-nowrap", className)} {...rest} />;
}

export function Tr({ className, ...rest }: ComponentProps<"tr">) {
  return <tr className={cx("last:[&>td]:border-b-0", className)} {...rest} />;
}

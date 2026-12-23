import { useSyncExternalStore } from "react";
import { dismissToast, getToasts, subscribeToasts, type ToastKind } from "../../lib/toastStore";
import { IconButton } from "./Button";
import { Icon, type IconName } from "./Icon";

const STYLE: Record<ToastKind, { icon: IconName; accent: string }> = {
  error: { icon: "alert", accent: "text-bad" },
  success: { icon: "check", accent: "text-ok" },
  info: { icon: "alert", accent: "text-info" },
};

/** Renders the toast stack. Errors are announced assertively, the rest politely. */
export function Toaster() {
  const toasts = useSyncExternalStore(subscribeToasts, getToasts, getToasts);
  return (
    <div className="pointer-events-none fixed inset-x-0 bottom-0 z-50 flex flex-col items-end gap-2 p-4 sm:inset-x-auto sm:right-0 sm:w-[26rem]" data-testid="toaster">
      {toasts.map((t) => (
        <div
          key={t.id}
          role={t.kind === "error" ? "alert" : "status"}
          className="pop-in pointer-events-auto flex w-full items-start gap-3 rounded-lg border border-line bg-surface p-3 shadow-pop"
        >
          <span className={STYLE[t.kind].accent}>
            <Icon name={STYLE[t.kind].icon} size={18} />
          </span>
          <div className="min-w-0 flex-1">
            <p className="text-sm font-medium">{t.title}</p>
            {t.message ? <p className="mt-0.5 text-[13px] break-words text-muted">{t.message}</p> : null}
          </div>
          <IconButton label="Dismiss notification" icon="close" onClick={() => dismissToast(t.id)} className="-m-1.5 size-8" />
        </div>
      ))}
    </div>
  );
}

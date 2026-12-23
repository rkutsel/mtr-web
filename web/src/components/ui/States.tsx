import type { ReactNode } from "react";
import { ApiError } from "../../api/client";
import { Button } from "./Button";
import { Icon, type IconName } from "./Icon";

/** Empty list or first-run state with a clear next action. */
export function EmptyState({ icon = "targets", title, children, action }: { icon?: IconName; title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex flex-col items-center gap-3 px-6 py-12 text-center">
      <div className="flex size-11 items-center justify-center rounded-full bg-surface-2 text-muted">
        <Icon name={icon} size={20} />
      </div>
      <h3 className="text-base font-semibold">{title}</h3>
      {children ? <p className="max-w-md text-sm text-muted">{children}</p> : null}
      {action}
    </div>
  );
}

/** A user-readable message for any thrown value. */
export function errorMessage(error: unknown): string {
  if (error instanceof ApiError) return error.message;
  if (error instanceof Error) return error.message;
  return "Something went wrong.";
}

/** Inline failure for an initial load, with a retry button. */
export function ErrorState({ error, onRetry, title = "Could not load this data" }: { error: unknown; onRetry?: () => void; title?: string }) {
  // 503 busy/unavailable is transient and the server recovers by itself: a calm state, not a failure.
  const busy = error instanceof ApiError && error.isBusy;
  return (
    <div role={busy ? "status" : "alert"} data-testid={busy ? "server-busy" : undefined} className="flex flex-col items-center gap-3 px-6 py-10 text-center">
      <div className={busy ? "flex size-11 items-center justify-center rounded-full bg-warn-soft text-warn" : "flex size-11 items-center justify-center rounded-full bg-bad-soft text-bad"}>
        <Icon name={busy ? "refresh" : "alert"} size={20} />
      </div>
      <h3 className="text-base font-semibold">{busy ? "Server busy" : title}</h3>
      <p className="max-w-md text-sm text-muted">
        {busy ? "The server is handling a lot of requests right now. This is temporary; try again in a moment." : errorMessage(error)}
      </p>
      {onRetry ? (
        <Button icon="refresh" onClick={onRetry}>
          Try again
        </Button>
      ) : null}
    </div>
  );
}

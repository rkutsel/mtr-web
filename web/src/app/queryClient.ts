import { MutationCache, QueryCache, QueryClient } from "@tanstack/react-query";
import { ApiError } from "../api/client";
import { keys } from "../api/hooks";
import { toast } from "../lib/toastStore";

declare module "@tanstack/react-query" {
  interface Register {
    mutationMeta: { silent?: boolean };
  }
}

function describe(error: unknown): string {
  if (error instanceof ApiError) return error.message;
  if (error instanceof Error) return error.message;
  return "Unexpected error.";
}

const MAX_RETRIES = 2;
/** Longest wait honoured from `Retry-After`, so a bad header cannot stall the UI. */
const MAX_RETRY_DELAY_MS = 30_000;

/** Retry transient failures only: never 4xx, and `busy`/`unavailable` get one more attempt. */
export function shouldRetry(count: number, error: unknown): boolean {
  if (error instanceof ApiError) {
    if (error.isBusy) return count < MAX_RETRIES + 1;
    if (error.status >= 400 && error.status < 500) return false;
  }
  return count < MAX_RETRIES;
}

/** Exponential backoff, or the server's `Retry-After` when it sent one. */
export function retryDelay(count: number, error: unknown): number {
  if (error instanceof ApiError && error.retryAfterSeconds !== null) {
    return Math.min(error.retryAfterSeconds * 1000, MAX_RETRY_DELAY_MS);
  }
  return Math.min(1000 * 2 ** count, 10_000);
}

/**
 * Builds the app's QueryClient.
 *
 * - Failed mutations raise an error toast unless the mutation sets `meta.silent`
 *   (forms that show the error inline).
 * - Failed *background* refetches (data already on screen) raise a toast; initial
 *   load failures are rendered inline by the page with a retry button instead.
 * - 503 busy/unavailable are retried with the server's `Retry-After`; pages show them as a
 *   non-fatal "server busy" state (see ErrorState), and background refetches stay quiet.
 * - 401s never toast: the session probe redirects to the login page.
 * - A 403 may mean that an admin changed the role: the user is read again, so the page adapts.
 */
export function createQueryClient(): QueryClient {
  const onForbidden = (error: unknown) => {
    if (error instanceof ApiError && error.status === 403) void client.invalidateQueries({ queryKey: keys.me });
  };
  const client = new QueryClient({
    queryCache: new QueryCache({
      onError: (error, query) => {
        onForbidden(error);
        if (error instanceof ApiError && error.isUnauthorized) return;
        if (query.state.data === undefined) return;
        if (error instanceof ApiError && error.isBusy) return;
        toast.error("Could not refresh data", describe(error));
      },
    }),
    mutationCache: new MutationCache({
      onError: (error, _variables, _result, mutation) => {
        onForbidden(error);
        if (mutation.meta?.silent) return;
        if (error instanceof ApiError && error.isUnauthorized) return;
        toast.error("Action failed", describe(error));
      },
    }),
    defaultOptions: {
      queries: {
        retry: shouldRetry,
        retryDelay,
        refetchOnWindowFocus: false,
      },
    },
  });
  return client;
}

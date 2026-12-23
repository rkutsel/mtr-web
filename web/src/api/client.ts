/**
 * Thin typed wrapper around `fetch` for the mtr-server REST API.
 *
 * - same-origin cookies (`mtr_session`)
 * - `x-mtr-client: web` on every non-GET request (server CSRF guard)
 * - JSON error bodies become {@link ApiError}
 * - a 401 from anywhere invokes the registered unauthorized handler
 */
import type { ApiErrorBody } from "./types";

export const API_BASE = "/api/v1";

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  /** Seconds the server asked us to wait (`Retry-After`) before retrying, when it sent one. */
  readonly retryAfterSeconds: number | null;

  constructor(status: number, code: string, message: string, retryAfterSeconds: number | null = null) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.retryAfterSeconds = retryAfterSeconds;
  }

  /** 503 `busy` / `unavailable`: a transient condition the server recovers from by itself. */
  get isBusy(): boolean {
    return this.status === 503 && (this.code === "busy" || this.code === "unavailable");
  }

  get isUnauthorized(): boolean {
    return this.status === 401;
  }
}

type Query = Record<string, string | number | boolean | null | undefined>;

export type RequestOptions = {
  query?: Query;
  body?: unknown;
  signal?: AbortSignal;
  /** Do not trigger the global 401 handler (used by login and the session probe). */
  skipUnauthorizedHandler?: boolean;
};

let unauthorizedHandler: (() => void) | null = null;

/** Registers the callback run on any 401 (the app navigates to /login). */
export function setUnauthorizedHandler(fn: (() => void) | null): void {
  unauthorizedHandler = fn;
}

/** Builds `path?query`, dropping null/undefined/empty values. */
export function buildUrl(path: string, query?: Query): string {
  const url = `${API_BASE}${path}`;
  if (!query) return url;
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null || value === "") continue;
    params.set(key, String(value));
  }
  const qs = params.toString();
  return qs ? `${url}?${qs}` : url;
}

/** Parses `Retry-After` (delta-seconds or HTTP date) into whole seconds, or null. */
export function parseRetryAfter(value: string | null, now: number = Date.now()): number | null {
  if (!value) return null;
  const trimmed = value.trim();
  if (/^\d+$/.test(trimmed)) return Number(trimmed);
  // Anything else numeric ("-3", "1.5") is malformed; Date.parse would read it as a year.
  if (/^[-+]?[\d.]+$/.test(trimmed)) return null;
  const at = Date.parse(trimmed);
  if (Number.isNaN(at)) return null;
  return Math.max(0, Math.ceil((at - now) / 1000));
}

async function parseError(res: Response): Promise<ApiError> {
  let code = "http_error";
  let message = `${res.status} ${res.statusText || "request failed"}`;
  try {
    const body = (await res.json()) as Partial<ApiErrorBody>;
    if (typeof body.error === "string") code = body.error;
    if (typeof body.message === "string" && body.message) message = body.message;
  } catch {
    // Non-JSON error body (e.g. a proxy error page): keep the status text.
  }
  return new ApiError(res.status, code, message, parseRetryAfter(res.headers.get("Retry-After")));
}

export async function request<T>(method: string, path: string, opts: RequestOptions = {}): Promise<T> {
  const headers: Record<string, string> = { Accept: "application/json" };
  if (method !== "GET") headers["x-mtr-client"] = "web";
  let body: string | undefined;
  if (opts.body !== undefined) {
    headers["Content-Type"] = "application/json";
    body = JSON.stringify(opts.body);
  }

  let res: Response;
  try {
    res = await fetch(buildUrl(path, opts.query), {
      method,
      headers,
      body,
      credentials: "same-origin",
      signal: opts.signal,
    });
  } catch (err) {
    if (err instanceof DOMException && err.name === "AbortError") throw err;
    throw new ApiError(0, "network", "Cannot reach the server. Check your connection and try again.");
  }

  if (!res.ok) {
    const error = await parseError(res);
    if (error.isUnauthorized && !opts.skipUnauthorizedHandler) unauthorizedHandler?.();
    throw error;
  }
  if (res.status === 204 || res.status === 205) return undefined as T;
  let text: string;
  try {
    text = await res.text();
  } catch (err) {
    if (err instanceof DOMException && err.name === "AbortError") throw err;
    throw new ApiError(0, "network", "The connection dropped while reading the response. Try again.");
  }
  if (!text) return undefined as T;
  try {
    return JSON.parse(text) as T;
  } catch {
    // A 2xx that is not JSON (captive portal, misrouted proxy page): report it as an API error, not a SyntaxError.
    throw new ApiError(res.status, "invalid_response", "The server sent an unexpected response. Try again.");
  }
}

export const api = {
  get: <T>(path: string, query?: Query, opts: Omit<RequestOptions, "query" | "body"> = {}) =>
    request<T>("GET", path, { ...opts, query }),
  post: <T>(path: string, body?: unknown, opts: Omit<RequestOptions, "body"> = {}) =>
    request<T>("POST", path, { ...opts, body }),
  put: <T>(path: string, body?: unknown) => request<T>("PUT", path, { body }),
  patch: <T>(path: string, body?: unknown) => request<T>("PATCH", path, { body }),
  delete: <T = void>(path: string) => request<T>("DELETE", path),
};

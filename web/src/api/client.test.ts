import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError, buildUrl, parseRetryAfter } from "./client";

function respond(body: string, init: ResponseInit = { status: 200 }) {
  vi.stubGlobal("fetch", vi.fn(() => Promise.resolve(new Response(init.status === 204 ? null : body, init))));
}

afterEach(() => vi.unstubAllGlobals());

describe("buildUrl", () => {
  it("drops empty query values", () => {
    expect(buildUrl("/series", { a: "1", b: "", c: undefined, d: null, e: 0 })).toBe("/api/v1/series?a=1&e=0");
  });
});

describe("request", () => {
  it("parses a JSON body", async () => {
    respond('{"ok":true}');
    await expect(api.get<{ ok: boolean }>("/x")).resolves.toEqual({ ok: true });
  });

  it("returns undefined for 204 and for an empty 200", async () => {
    respond("", { status: 204 });
    await expect(api.delete("/x")).resolves.toBeUndefined();
    respond("");
    await expect(api.get("/x")).resolves.toBeUndefined();
  });

  it("turns a non-JSON 200 into an ApiError instead of a SyntaxError", async () => {
    respond("<html>captive portal</html>");
    const err = await api.get("/x").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect(err).toMatchObject({ status: 200, code: "invalid_response" });
  });

  it("maps JSON error bodies to ApiError", async () => {
    respond('{"error":"not_found","message":"no such agent"}', { status: 404 });
    await expect(api.get("/x")).rejects.toMatchObject({ status: 404, code: "not_found", message: "no such agent" });
  });

  it("reports network failures as ApiError(0)", async () => {
    vi.stubGlobal("fetch", vi.fn(() => Promise.reject(new TypeError("failed"))));
    await expect(api.get("/x")).rejects.toMatchObject({ status: 0, code: "network" });
  });
});

describe("parseRetryAfter", () => {
  const now = Date.parse("2026-06-01T12:00:00Z");
  it("reads delta-seconds", () => {
    expect(parseRetryAfter("5")).toBe(5);
    expect(parseRetryAfter(" 120 ")).toBe(120);
    expect(parseRetryAfter("0")).toBe(0);
  });
  it("reads an HTTP date relative to now and never goes negative", () => {
    expect(parseRetryAfter("Mon, 01 Jun 2026 12:00:30 GMT", now)).toBe(30);
    expect(parseRetryAfter("Mon, 01 Jun 2026 11:00:00 GMT", now)).toBe(0);
  });
  it("returns null for missing or unparseable values", () => {
    expect(parseRetryAfter(null)).toBeNull();
    expect(parseRetryAfter("")).toBeNull();
    expect(parseRetryAfter("soon")).toBeNull();
    expect(parseRetryAfter("-3")).toBeNull();
    expect(parseRetryAfter("1.5")).toBeNull();
  });
});

describe("503 busy", () => {
  it("carries Retry-After on the ApiError and flags it as busy", async () => {
    respond('{"error":"busy","message":"too many requests in flight"}', { status: 503, headers: { "Retry-After": "7" } });
    const err = await api.get("/x").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect(err).toMatchObject({ status: 503, code: "busy", retryAfterSeconds: 7, isBusy: true });
  });
  it("treats unavailable as busy but a plain 503 or a 500 as a failure", () => {
    expect(new ApiError(503, "unavailable", "x").isBusy).toBe(true);
    expect(new ApiError(503, "http_error", "x").isBusy).toBe(false);
    expect(new ApiError(500, "busy", "x").isBusy).toBe(false);
  });
});

import { describe, expect, it } from "vitest";
import { ApiError } from "../api/client";
import { keys } from "../api/hooks";
import { createQueryClient, retryDelay, shouldRetry } from "./queryClient";

const busy = (retryAfter: number | null = null) => new ApiError(503, "busy", "busy", retryAfter);

describe("shouldRetry", () => {
  it("retries a transient failure twice", () => {
    const err = new ApiError(500, "internal", "boom");
    expect(shouldRetry(0, err)).toBe(true);
    expect(shouldRetry(1, err)).toBe(true);
    expect(shouldRetry(2, err)).toBe(false);
    expect(shouldRetry(0, new ApiError(0, "network", "offline"))).toBe(true);
  });
  it("gives a busy server one more attempt", () => {
    expect(shouldRetry(2, busy())).toBe(true);
    expect(shouldRetry(3, busy())).toBe(false);
    expect(shouldRetry(2, new ApiError(503, "unavailable", "x"))).toBe(true);
  });
  it("never retries a client error", () => {
    for (const status of [400, 401, 404, 409, 429]) expect(shouldRetry(0, new ApiError(status, "x", "x"))).toBe(false);
  });
  it("retries errors that are not ApiErrors", () => {
    expect(shouldRetry(0, new Error("x"))).toBe(true);
    expect(shouldRetry(2, new Error("x"))).toBe(false);
  });
});

describe("retryDelay", () => {
  it("honours Retry-After", () => {
    expect(retryDelay(0, busy(3))).toBe(3000);
    expect(retryDelay(2, busy(0))).toBe(0);
  });
  it("caps a huge Retry-After", () => {
    expect(retryDelay(0, busy(3600))).toBe(30_000);
  });
  it("backs off exponentially without a header, up to 10 s", () => {
    expect(retryDelay(0, busy())).toBe(1000);
    expect(retryDelay(1, new Error("x"))).toBe(2000);
    expect(retryDelay(2, new ApiError(500, "internal", "x"))).toBe(4000);
    expect(retryDelay(9, new Error("x"))).toBe(10_000);
  });
});

describe("a 403", () => {
  it("reads the user again, in case the role changed", async () => {
    const client = createQueryClient();
    client.setQueryData(keys.me, { id: "u1", username: "jo", role: "admin" });
    const forbidden = () => Promise.reject(new ApiError(403, "forbidden", "this needs the admin role"));
    await expect(client.fetchQuery({ queryKey: keys.users, queryFn: forbidden, retry: false })).rejects.toThrow();
    expect(client.getQueryState(keys.me)?.isInvalidated).toBe(true);
    client.clear();
  });
});

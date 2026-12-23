/** Streaming of one ad-hoc MTR session (`GET /mtr/{id}/events`). */
import { useEffect, useState } from "react";
import { API_BASE } from "./client";
import type { AdhocUpdate } from "./types";

export type AdhocStreamState = {
  update: AdhocUpdate | null;
  /** The stream ended after `done`, or failed for good. */
  finished: boolean;
  /** Transport-level failure (not an error reported by the agent). */
  connectionError: string | null;
};

const INITIAL: AdhocStreamState = { update: null, finished: false, connectionError: null };

/**
 * Subscribes to a session's updates while `sessionId` is set. The server ends
 * the stream after the update with `done = true`; we close then so
 * `EventSource` does not reconnect and replay the final update.
 */
export function useAdhocStream(sessionId: string | null): AdhocStreamState {
  const [state, setState] = useState<{ id: string | null; value: AdhocStreamState }>({ id: null, value: INITIAL });

  useEffect(() => {
    if (!sessionId) return;
    const es = new EventSource(`${API_BASE}/mtr/${sessionId}/events`, { withCredentials: true });
    let done = false;
    const set = (value: AdhocStreamState) => setState({ id: sessionId, value });
    es.addEventListener("update", (e) => {
      try {
        const update = JSON.parse((e as MessageEvent<string>).data) as AdhocUpdate;
        done = update.done || update.error !== null;
        set({ update, finished: done, connectionError: null });
        if (done) es.close();
      } catch {
        // Ignore malformed frames.
      }
    });
    es.onerror = () => {
      if (done) return;
      // The server closes the stream when the session ends; a failed reconnect lands here too.
      es.close();
      setState((prev) => ({
        id: sessionId,
        value: {
          update: prev.id === sessionId ? prev.value.update : null,
          finished: true,
          connectionError: "Lost connection to the live stream.",
        },
      }));
    };
    return () => es.close();
  }, [sessionId]);

  return sessionId && state.id === sessionId ? state.value : INITIAL;
}

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";

// React only allows act() when this flag is set; the jsdom component tests opt in here.
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

export interface Mounted {
  container: HTMLElement;
  client: QueryClient;
  /** Re-render with a new element inside the same providers. */
  render: (el: ReactElement) => Promise<void>;
  unmount: () => Promise<void>;
  /** Flush pending microtasks and timers inside act(). */
  settle: (ms?: number) => Promise<void>;
}

/**
 * Mount `el` into jsdom inside a router and a query client (no retries, no cache time).
 * Component tests use this instead of a testing library.
 */
export async function mount(el: ReactElement, opts: { route?: string; client?: QueryClient } = {}): Promise<Mounted> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const client = opts.client ?? new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  const root: Root = createRoot(container);
  const wrap = (node: ReactElement) => (
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={[opts.route ?? "/"]}>{node}</MemoryRouter>
    </QueryClientProvider>
  );
  await act(async () => {
    root.render(wrap(el));
  });
  return {
    container,
    client,
    render: async (next) => {
      await act(async () => {
        root.render(wrap(next));
      });
    },
    unmount: async () => {
      await act(async () => {
        root.unmount();
      });
      container.remove();
      client.clear();
    },
    settle: async (ms = 0) => {
      await act(async () => {
        await new Promise((r) => setTimeout(r, ms));
      });
    },
  };
}

/** Dispatch a click inside act(). */
export async function click(el: Element): Promise<void> {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
  });
}

/** Text of the element with whitespace collapsed. */
export function text(el: Element | null): string {
  return (el?.textContent ?? "").replace(/\s+/g, " ").trim();
}

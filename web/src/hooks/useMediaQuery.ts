import { useSyncExternalStore } from "react";

/**
 * Whether a CSS media query currently matches; re-renders when it changes.
 * `fallback` is used where `matchMedia` does not exist (server render, jsdom).
 */
export function useMediaQuery(query: string, fallback: boolean): boolean {
  const supported = typeof window !== "undefined" && typeof window.matchMedia === "function";
  return useSyncExternalStore(
    (onChange) => {
      if (!supported) return () => undefined;
      const media = window.matchMedia(query);
      media.addEventListener("change", onChange);
      return () => media.removeEventListener("change", onChange);
    },
    () => (supported ? window.matchMedia(query).matches : fallback),
    () => fallback,
  );
}

/** Tailwind's `md` breakpoint: the wide layout of tables and navigation. */
export const MD_UP = "(min-width: 768px)";

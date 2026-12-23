import { useSyncExternalStore } from "react";
import { effectiveTheme } from "../lib/theme";

function subscribe(onChange: () => void): () => void {
  const observer = new MutationObserver(onChange);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
  const media = window.matchMedia("(prefers-color-scheme: dark)");
  media.addEventListener("change", onChange);
  return () => {
    observer.disconnect();
    media.removeEventListener("change", onChange);
  };
}

/** The theme currently in effect (`light` or `dark`); re-renders on toggle or OS change. */
export function useEffectiveTheme(): "light" | "dark" {
  return useSyncExternalStore(subscribe, effectiveTheme, () => "light");
}

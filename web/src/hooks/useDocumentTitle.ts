import { useEffect } from "react";

/** Sets `document.title` to "<title> · mtrapp" while the calling page is mounted. */
export function useDocumentTitle(title: string): void {
  useEffect(() => {
    const previous = document.title;
    document.title = title ? `${title} · mtrapp` : "mtrapp";
    return () => {
      document.title = previous;
    };
  }, [title]);
}

import { useEffect, useState } from "react";

/**
 * Becomes true once the element has come near the viewport, and stays true
 * (the data it gated keeps itself fresh through live events). Use it to defer
 * per-row requests for tables whose rows start off screen. Without
 * IntersectionObserver the element counts as visible.
 *
 * Returns `[ref, inView]`; pass `ref` to the element.
 */
export function useInView<T extends Element>(rootMargin = "200px"): [(node: T | null) => void, boolean] {
  const [inView, setInView] = useState(() => typeof IntersectionObserver === "undefined");
  const [node, setNode] = useState<T | null>(null);

  useEffect(() => {
    if (!node || inView) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) setInView(true);
      },
      { rootMargin },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [node, inView, rootMargin]);

  return [setNode, inView];
}

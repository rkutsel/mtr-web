/** Small colour helpers for canvas drawing, where CSS `var()` and `color-mix()` are unavailable. */

/** Converts `#rgb` or `#rrggbb` to `rgba(...)` with the given alpha; other inputs are returned unchanged. */
export function withAlpha(color: string, alpha: number): string {
  const m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(color.trim());
  const hex = m?.[1];
  if (!hex) return color;
  const full = hex.length === 3 ? [...hex].map((c) => c + c).join("") : hex;
  const n = Number.parseInt(full, 16);
  const a = Math.min(1, Math.max(0, alpha));
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${a})`;
}

/**
 * Categorical colour for the nth distinct item (golden-angle hue steps keep
 * neighbours distinct). Lightness is tuned per theme for contrast.
 */
export function categoricalColor(index: number, dark: boolean): string {
  const hue = Math.round((210 + index * 137.508) % 360);
  return `hsl(${hue} ${dark ? 60 : 55}% ${dark ? 66 : 45}%)`;
}

/** Stable colour assignment for path hashes, in order of first appearance. */
export function assignPathColors(hashes: readonly string[], dark: boolean): Map<string, string> {
  const out = new Map<string, string>();
  for (const h of hashes) {
    if (h !== "" && !out.has(h)) out.set(h, categoricalColor(out.size, dark));
  }
  return out;
}

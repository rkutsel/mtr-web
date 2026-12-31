import uPlot from "uplot";
import "uplot/dist/uPlot.min.css";
import { useEffect, useMemo, useRef, useState } from "react";
import type { RouteChange, SeriesPoint } from "../api/types";
import { useEffectiveTheme } from "../hooks/useEffectiveTheme";
import { KIND_META, kindMeta } from "../lib/changes";
import { assignPathColors, withAlpha } from "../lib/color";
import { formatAbsolute, formatMs, formatPct, shortHash } from "../lib/format";
import { isZoomed, partialMarks, pathSegments, reachLabelAt, toChartData, toMarkers, type ChangeMarker, type ChartData, type PathSegment } from "../lib/series";
import { cssVar } from "../lib/theme";

type Props = {
  points: readonly SeriesPoint[];
  changes: readonly RouteChange[];
  selectedChangeId: string | null;
  onSelectChange: (id: string) => void;
  height?: number;
  /** Legend names by path hash (AS chain or "Path A"); paths without an entry show their short hash. */
  pathLabels?: ReadonlyMap<string, string>;
  /**
   * Changing this (for example the selected time range) resets any user zoom.
   * Without a change, live data updates keep the zoomed window in place.
   */
  resetKey?: string | number;
};

/** Everything the draw hooks need at paint time; kept in a ref so the chart is not rebuilt on every change. */
type Live = {
  data: ChartData;
  markers: ChangeMarker[];
  segments: PathSegment[];
  pathColors: Map<string, string>;
  selectedId: string | null;
  onSelect: (id: string) => void;
};

type Palette = {
  avg: string;
  band: string;
  loss: string;
  partial: string;
  grid: string;
  text: string;
  kinds: Record<string, string>;
};

const MARKER_HIT_PX = 8;
const STRIP_HEIGHT = 6;

/** Scale range [-gap, hi] leaving room under zero for the path strip. */
function zeroGap(hi: number): [number, number] {
  return [-hi * 0.07, hi];
}

function readPalette(): Palette {
  const kinds: Record<string, string> = {};
  for (const meta of Object.values(KIND_META)) kinds[meta.kind] = cssVar(meta.cssVar, "#888");
  return {
    avg: cssVar("--chart-avg", "#2459d6"),
    band: cssVar("--chart-band", "rgba(36,89,214,0.14)"),
    loss: cssVar("--chart-loss", "#c3262e"),
    partial: cssVar("--warn", "#b45309"),
    grid: cssVar("--chart-grid", "rgba(90,101,119,0.18)"),
    text: cssVar("--text-muted", "#5a6577"),
    kinds,
  };
}

function nearestMarker(u: uPlot, live: Live, cssX: number): ChangeMarker | null {
  let best: ChangeMarker | null = null;
  let bestDist = MARKER_HIT_PX;
  for (const m of live.markers) {
    const dist = Math.abs(u.valToPos(m.x, "x") - cssX);
    if (dist <= bestDist) {
      best = m;
      bestDist = dist;
    }
  }
  return best;
}

/** Draws path-change markers (vertical lines) and the path strip along the bottom of the plot. */
function overlayPlugin(live: { current: Live }, palette: Palette): uPlot.Plugin {
  return {
    hooks: {
      draw: (u) => {
        const { ctx } = u;
        const { left, top, width, height } = u.bbox;
        const dpr = window.devicePixelRatio || 1;
        ctx.save();
        ctx.beginPath();
        ctx.rect(left, top, width, height);
        ctx.clip();

        for (const seg of live.current.segments) {
          const color = live.current.pathColors.get(seg.pathHash);
          if (!color) continue;
          const x0 = Math.round(u.valToPos(seg.start, "x", true));
          const x1 = Math.round(u.valToPos(seg.end, "x", true));
          ctx.fillStyle = color;
          ctx.fillRect(x0, top + height - STRIP_HEIGHT * dpr, Math.max(2 * dpr, x1 - x0), STRIP_HEIGHT * dpr);
        }

        // Buckets where only some of the runs reached the destination: a ring on the average line.
        const partialColor = palette.partial;
        ctx.lineWidth = 1.5 * dpr;
        ctx.strokeStyle = partialColor;
        ctx.fillStyle = "transparent";
        for (const { x: px, y: py } of partialMarks(live.current.data)) {
          const cx = u.valToPos(px, "x", true);
          const cy = u.valToPos(py, "rtt", true);
          ctx.beginPath();
          ctx.arc(cx, cy, 4 * dpr, 0, Math.PI * 2);
          ctx.stroke();
        }

        for (const m of live.current.markers) {
          const x = Math.round(u.valToPos(m.x, "x", true));
          const color = palette.kinds[m.kind] ?? palette.text;
          const selected = m.id === live.current.selectedId;
          ctx.strokeStyle = color;
          ctx.lineWidth = (selected ? 2.5 : m.flapping ? 1.5 : 1.25) * dpr;
          ctx.setLineDash(selected ? [] : [4 * dpr, 4 * dpr]);
          ctx.beginPath();
          ctx.moveTo(x, top);
          ctx.lineTo(x, top + height - STRIP_HEIGHT * dpr);
          ctx.stroke();
          // Head marker: a diamond, larger when selected.
          const r = (selected ? 6 : 4) * dpr;
          ctx.setLineDash([]);
          ctx.fillStyle = color;
          ctx.beginPath();
          ctx.moveTo(x, top + 2 * dpr);
          ctx.lineTo(x + r, top + 2 * dpr + r);
          ctx.lineTo(x, top + 2 * dpr + 2 * r);
          ctx.lineTo(x - r, top + 2 * dpr + r);
          ctx.closePath();
          ctx.fill();
        }
        ctx.restore();
      },
    },
  };
}

/** Reports whether the x scale is zoomed into a sub-range of the data (drag-zoom or reset). */
function zoomPlugin(onZoom: (zoomed: boolean) => void): uPlot.Plugin {
  return {
    hooks: {
      setScale: (u, key) => {
        if (key !== "x") return;
        onZoom(isZoomed(u.scales.x?.min, u.scales.x?.max, u.data[0] ?? []));
      },
    },
  };
}

/** Hover tooltip and click-to-select for markers. The tooltip is built with DOM text nodes only. */
function interactionPlugin(live: { current: Live }): uPlot.Plugin {
  let tip: HTMLDivElement | null = null;
  return {
    hooks: {
      ready: (u) => {
        tip = document.createElement("div");
        tip.setAttribute("role", "presentation");
        Object.assign(tip.style, {
          position: "absolute",
          display: "none",
          pointerEvents: "none",
          zIndex: "5",
          padding: "6px 8px",
          borderRadius: "6px",
          border: "1px solid var(--line-strong)",
          background: "var(--surface)",
          color: "var(--text)",
          boxShadow: "var(--shadow-lg)",
          fontSize: "12px",
          lineHeight: "1.45",
          whiteSpace: "nowrap",
        });
        u.over.appendChild(tip);
        u.over.addEventListener("click", (e) => {
          if (u.select.width > 2) return;
          const hit = nearestMarker(u, live.current, e.offsetX);
          if (hit) live.current.onSelect(hit.id);
        });
      },
      setCursor: (u) => {
        if (!tip) return;
        const { left, idx } = u.cursor;
        if (left == null || left < 0 || idx == null) {
          tip.style.display = "none";
          u.over.style.cursor = "";
          return;
        }
        const data = live.current.data;
        const marker = nearestMarker(u, live.current, left);
        u.over.style.cursor = marker ? "pointer" : "";
        tip.replaceChildren();
        const addLine = (text: string, bold = false) => {
          const line = document.createElement("div");
          line.textContent = text;
          if (bold) line.style.fontWeight = "600";
          tip?.appendChild(line);
        };
        const t = data.x[idx];
        if (t === undefined) {
          tip.style.display = "none";
          return;
        }
        if (marker) {
          const meta = kindMeta(marker.kind);
          addLine(`${meta.label}${marker.flapping ? " (flapping)" : ""}`, true);
          addLine(formatAbsolute(new Date(marker.x * 1000).toISOString()));
          addLine("Click to inspect");
        } else {
          addLine(formatAbsolute(new Date(t * 1000).toISOString()), true);
          addLine(`avg ${formatMs(data.avg[idx])}  best ${formatMs(data.best[idx])}  worst ${formatMs(data.worst[idx])}`);
          addLine(`loss ${formatPct(data.loss[idx])}`);
          const reached = reachLabelAt(data, idx);
          if (reached) addLine(reached);
          addLine(`path ${shortHash(data.path[idx])}`);
        }
        tip.style.display = "block";
        const overWidth = u.over.clientWidth;
        const tipWidth = tip.offsetWidth;
        const x = left + 14 + tipWidth > overWidth ? left - 14 - tipWidth : left + 14;
        tip.style.left = `${Math.max(0, x)}px`;
        tip.style.top = `${Math.max(0, (u.cursor.top ?? 0) + 14)}px`;
      },
    },
  };
}

/**
 * Latency chart: average RTT line with a best/worst band, packet loss on a
 * second axis, a strip showing which path was active, and vertical markers at
 * route changes. Selecting a marker (click) reports its change id.
 */
export function LatencyChart({ points, changes, selectedChangeId, onSelectChange, height = 320, resetKey, pathLabels }: Props) {
  const theme = useEffectiveTheme();
  const hostRef = useRef<HTMLDivElement>(null);
  const plotRef = useRef<uPlot | null>(null);
  const zoomedRef = useRef(false);
  const resetKeyRef = useRef(resetKey);
  const [zoomed, setZoomedState] = useState(false);

  const data = useMemo(() => toChartData(points), [points]);
  const derived = useMemo(() => {
    const minX = data.x[0] ?? 0;
    const maxX = data.x[data.x.length - 1] ?? 0;
    const markers = toMarkers(changes, minX, maxX);
    const segments = pathSegments(data);
    const pathColors = assignPathColors(data.path, theme === "dark");
    return { markers, segments, pathColors };
  }, [data, changes, theme]);

  const liveRef = useRef<Live>({ data, ...derived, selectedId: selectedChangeId, onSelect: onSelectChange });

  // Publish the latest props to the draw hooks, then repaint.
  useEffect(() => {
    liveRef.current = { data, ...derived, selectedId: selectedChangeId, onSelect: onSelectChange };
    plotRef.current?.redraw(false);
  }, [data, derived, selectedChangeId, onSelectChange]);

  // (Re)create the plot when the theme changes; it reads CSS colours at creation.
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const palette = readPalette();
    zoomedRef.current = false;
    setZoomedState(false);
    const axisBase = {
      stroke: palette.text,
      grid: { stroke: palette.grid, width: 1 },
      ticks: { stroke: palette.grid, width: 1 },
      font: "11px system-ui, sans-serif",
    };
    const opts: uPlot.Options = {
      width: Math.max(host.clientWidth, 280),
      height,
      padding: [12, 8, 0, 0],
      legend: { show: false },
      cursor: { drag: { x: true, y: false, setScale: true }, points: { size: 7 } },
      scales: {
        x: { time: true },
        // The lower bound sits below zero so the path strip does not cover the 0 line.
        rtt: { range: (_u, _min, max) => zeroGap(Math.max(1, max * 1.15)) },
        loss: { range: (_u, _min, max) => zeroGap(Math.max(5, max * 1.2)) },
      },
      axes: [
        { ...axisBase, grid: { ...axisBase.grid, show: false } },
        { ...axisBase, scale: "rtt", size: 56, values: (_u, v) => v.map((n) => (n < 0 ? "" : `${n} ms`)) },
        { ...axisBase, scale: "loss", side: 1, size: 48, grid: { show: false }, values: (_u, v) => v.map((n) => (n < 0 ? "" : `${n}%`)) },
      ],
      series: [
        {},
        { label: "Worst", scale: "rtt", stroke: withAlpha(palette.avg, 0.35), width: 1, points: { show: false } },
        { label: "Best", scale: "rtt", stroke: withAlpha(palette.avg, 0.35), width: 1, points: { show: false } },
        { label: "Average", scale: "rtt", stroke: palette.avg, width: 2, points: { show: false } },
        {
          label: "Loss",
          scale: "loss",
          stroke: palette.loss,
          width: 1.5,
          fill: withAlpha(palette.loss, 0.16),
          paths: uPlot.paths.stepped?.({ align: 1 }),
          points: { show: false },
        },
      ],
      bands: [{ series: [1, 2], fill: palette.band }],
      plugins: [
        overlayPlugin(liveRef, palette),
        interactionPlugin(liveRef),
        zoomPlugin((z) => {
          zoomedRef.current = z;
          setZoomedState(z);
        }),
      ],
    };
    const d = liveRef.current.data;
    const plot = new uPlot(opts, [d.x, d.worst, d.best, d.avg, d.loss], host);
    plotRef.current = plot;

    const observer = new ResizeObserver(() => {
      const width = Math.max(host.clientWidth, 280);
      if (width !== plot.width) plot.setSize({ width, height });
    });
    observer.observe(host);
    return () => {
      observer.disconnect();
      plot.destroy();
      plotRef.current = null;
    };
  }, [theme, height]);

  // New data: keep the user's zoom unless the range selection changed or nothing is zoomed.
  useEffect(() => {
    const rangeChanged = resetKeyRef.current !== resetKey;
    resetKeyRef.current = resetKey;
    plotRef.current?.setData([data.x, data.worst, data.best, data.avg, data.loss], rangeChanged || !zoomedRef.current);
  }, [data, theme, height, resetKey]);

  function resetZoom() {
    plotRef.current?.setData([data.x, data.worst, data.best, data.avg, data.loss], true);
  }

  const label = `Latency chart: ${data.x.length} runs, ${derived.markers.length} route changes`;
  return (
    <div>
      {zoomed ? (
        <div className="mb-1 flex justify-end">
          <button
            type="button"
            onClick={resetZoom}
            className="rounded-md border border-line-strong bg-surface px-2 py-1 text-xs font-medium hover:bg-surface-2"
            data-testid="reset-zoom"
          >
            Reset zoom
          </button>
        </div>
      ) : null}
      <div ref={hostRef} role="img" aria-label={label} data-testid="latency-chart" style={{ minHeight: height }} />
      <PathLegend segments={derived.segments} colors={derived.pathColors} labels={pathLabels} />
    </div>
  );
}

/** Legend for the path strip: one swatch per distinct path, named by its AS chain when known. */
export function PathLegend({ segments, colors, labels }: { segments: readonly PathSegment[]; colors: Map<string, string>; labels?: ReadonlyMap<string, string> }) {
  const hashes = [...new Set(segments.map((s) => s.pathHash))];
  if (hashes.length === 0) return null;
  return (
    <ul className="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted" aria-label="Paths seen in this range">
      <li className="font-medium">Path</li>
      {hashes.map((h) => (
        <li key={h} className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className="inline-block h-1.5 w-4 rounded-sm" style={{ background: colors.get(h) }} />
          <span className="mono" title={`Path ${shortHash(h)}`}>
            {labels?.get(h) ?? shortHash(h)}
          </span>
        </li>
      ))}
    </ul>
  );
}

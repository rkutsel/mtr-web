import * as maplibregl from "maplibre-gl";
import "maplibre-gl/dist/maplibre-gl.css";
// maplibre-gl 6 locates its worker next to its own script, which a bundler does
// not emit. Let Vite emit the worker as an asset and point maplibre at it.
import workerUrl from "maplibre-gl/dist/maplibre-gl-worker.mjs?url";
import { useEffect, useMemo, useRef, useState } from "react";
import type { Agent } from "../api/types";
import { useEffectiveTheme } from "../hooks/useEffectiveTheme";
import { cx } from "./ui/cx";
import { Icon } from "./ui/Icon";

maplibregl.setWorkerUrl(workerUrl);

/** Vector basemap. Only country borders and labels are needed at fleet scale. */
export const MAP_STYLE_URL = "https://demotiles.maplibre.org/style.json";

type Located = Agent & { lat: number; lon: number };

function isLocated(a: Agent): a is Located {
  return a.lat !== null && a.lon !== null;
}

function webglAvailable(): boolean {
  try {
    const canvas = document.createElement("canvas");
    return Boolean(canvas.getContext("webgl2") ?? canvas.getContext("webgl"));
  } catch {
    return false;
  }
}

function markerLabel(a: Agent): string {
  const place = a.region ? `, ${a.region}` : "";
  return `${a.name}${place}: ${a.online ? "online" : "offline"}`;
}

type Props = {
  agents: readonly Agent[];
  onSelect?: (agentId: string) => void;
  className?: string;
};

/**
 * World map of the fleet: one marker per agent that has coordinates, green when
 * online and red when offline. Agents without coordinates are listed beneath the
 * map. When WebGL is unavailable the map is replaced by a plain list.
 */
export function AgentMap({ agents, onSelect, className }: Props) {
  const theme = useEffectiveTheme();
  const containerRef = useRef<HTMLDivElement>(null);
  const mapRef = useRef<maplibregl.Map | null>(null);
  const markersRef = useRef<maplibregl.Marker[]>([]);
  const onSelectRef = useRef(onSelect);
  const [supported] = useState(webglAvailable);
  const [failed, setFailed] = useState(false);
  const [ready, setReady] = useState(false);

  const located = useMemo(() => agents.filter(isLocated), [agents]);
  const unlocated = useMemo(() => agents.filter((a) => !isLocated(a)), [agents]);
  const useMap = supported && !failed;

  useEffect(() => {
    onSelectRef.current = onSelect;
  }, [onSelect]);

  // Create the map once.
  useEffect(() => {
    const container = containerRef.current;
    if (!useMap || !container) return;
    let map: maplibregl.Map;
    try {
      map = new maplibregl.Map({
        container,
        style: MAP_STYLE_URL,
        center: [10, 25],
        zoom: 0.8,
        minZoom: 0.5,
        attributionControl: { compact: true },
        cooperativeGestures: true,
      });
    } catch {
      queueMicrotask(() => setFailed(true));
      return;
    }
    map.addControl(new maplibregl.NavigationControl({ showCompass: false }), "top-right");
    map.on("load", () => setReady(true));
    mapRef.current = map;
    return () => {
      for (const m of markersRef.current) m.remove();
      markersRef.current = [];
      map.remove();
      mapRef.current = null;
      setReady(false);
    };
  }, [useMap]);

  // Keep markers in sync with the agent list.
  useEffect(() => {
    const map = mapRef.current;
    if (!map) return;
    for (const m of markersRef.current) m.remove();
    markersRef.current = located.map((agent) => {
      const el = document.createElement("button");
      el.type = "button";
      el.className = "agent-marker";
      el.dataset.online = String(agent.online);
      el.setAttribute("aria-label", markerLabel(agent));
      el.title = markerLabel(agent);
      el.addEventListener("click", () => onSelectRef.current?.(agent.id));
      return new maplibregl.Marker({ element: el }).setLngLat([agent.lon, agent.lat]).addTo(map);
    });
    if (located.length > 0) {
      const bounds = new maplibregl.LngLatBounds();
      for (const a of located) bounds.extend([a.lon, a.lat]);
      map.fitBounds(bounds, { padding: 60, maxZoom: 4, duration: 0 });
    }
  }, [located, ready]);

  return (
    <div className={cx("w-full min-w-0 overflow-hidden", className)}>
      {useMap ? (
        <div
          ref={containerRef}
          role="region"
          aria-label="Map of agents"
          data-testid="agent-map"
          className={cx("h-72 w-full overflow-hidden rounded-md border border-line bg-surface-2 md:h-80", theme === "dark" && "[&_canvas]:brightness-[0.72] [&_canvas]:saturate-[0.8]")}
        />
      ) : (
        <ul aria-label="Agents" className="grid gap-2 sm:grid-cols-2" data-testid="agent-map-fallback">
          {located.map((a) => (
            <li key={a.id}>
              <button
                type="button"
                onClick={() => onSelect?.(a.id)}
                className="flex w-full items-center gap-2 rounded-md border border-line px-3 py-2 text-left text-sm hover:bg-surface-2"
              >
                <span aria-hidden="true" className={cx("size-2.5 shrink-0 rounded-full", a.online ? "bg-ok" : "bg-bad")} />
                <span className="min-w-0 flex-1 truncate">{markerLabel(a)}</span>
                <span className="mono text-xs text-muted">
                  {a.lat.toFixed(1)}, {a.lon.toFixed(1)}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted">
        <span className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className="size-2.5 rounded-full bg-ok" /> Online
        </span>
        <span className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className="size-2.5 rounded-full bg-bad" /> Offline
        </span>
        {unlocated.length > 0 ? (
          <span className="inline-flex items-center gap-1.5" title={unlocated.map((a) => a.name).join(", ")}>
            <Icon name="alert" size={13} />
            {unlocated.length} without coordinates: {unlocated.map((a) => a.name).join(", ")}
          </span>
        ) : null}
      </div>
    </div>
  );
}

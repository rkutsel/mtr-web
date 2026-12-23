import "@xyflow/react/dist/style.css";
import { Background, Handle, MarkerType, Position, ReactFlow, ReactFlowProvider, useNodesInitialized, useNodesState, useReactFlow, useViewportStore, type Edge, type Node, type NodeProps } from "@xyflow/react";
import { memo, useEffect, useMemo } from "react";
import type { PathInfo } from "../api/types";
import { buildHopGraph, divergingTtls, maxNodesPerTtl, type HighlightState, type HopGraphNode } from "../lib/hopGraph";
import { formatAsn } from "../lib/format";
import { IconButton } from "./ui/Button";
import { cx } from "./ui/cx";

type Props = {
  paths: readonly PathInfo[];
  /** Path hash the route left (highlighted red). */
  from?: string | null;
  /** Path hash the route moved to (highlighted green). */
  to?: string | null;
  agentName: string;
  height?: number;
};

type HopNodeData = { node: HopGraphNode; label: string };
type HopFlowNode = Node<HopNodeData, "hop">;

const NODE_WIDTH = 156;
const ROW_HEIGHT = 84;
/** Share of the canvas kept free around the fitted graph, so no node touches the edge. */
const FIT_PADDING = 0.15;
const FIT_OPTIONS = { padding: FIT_PADDING, minZoom: 0.1, maxZoom: 1.25 } as const;

/**
 * Fits every node into the canvas: when the graph mounts, whenever the canvas is resized
 * (React Flow observes its container and updates the viewport size) and whenever the graph
 * changes, which includes selecting another change. Must be rendered inside `ReactFlow`.
 */
function FitView({ layout }: { layout: unknown }) {
  const flow = useReactFlow();
  const initialized = useNodesInitialized();
  const width = useViewportStore((s) => s.width);
  const height = useViewportStore((s) => s.height);

  useEffect(() => {
    if (!initialized || width === 0 || height === 0) return;
    // After the nodes of a new layout have been laid out, not before.
    const frame = requestAnimationFrame(() => void flow.fitView(FIT_OPTIONS));
    return () => cancelAnimationFrame(frame);
  }, [flow, initialized, width, height, layout]);

  return null;
}

/** Zoom and fit buttons in a bar above the canvas, so they never cover nodes. */
function ZoomControls() {
  const flow = useReactFlow();
  return (
    <div role="group" aria-label="Graph zoom" className="flex items-center gap-1">
      <IconButton icon="plus" label="Zoom in" onClick={() => void flow.zoomIn({ duration: 150 })} />
      <IconButton icon="minus" label="Zoom out" onClick={() => void flow.zoomOut({ duration: 150 })} />
      <IconButton icon="fit" label="Fit whole path" onClick={() => void flow.fitView({ ...FIT_OPTIONS, duration: 150 })} />
    </div>
  );
}

const STATE_COLOR: Record<HighlightState, string> = {
  both: "var(--path-both)",
  from: "var(--path-from)",
  to: "var(--path-to)",
  other: "var(--line-strong)",
  neutral: "var(--path-both)",
};

const STATE_LABEL: Record<HighlightState, string> = {
  both: "on both paths",
  from: "only on the old path",
  to: "only on the new path",
  other: "on another path",
  neutral: "",
};

const HopNode = memo(function HopNode({ data }: NodeProps<HopFlowNode>) {
  const { node, label } = data;
  const color = STATE_COLOR[node.state];
  const dim = node.state === "other";
  return (
    <div
      data-testid="hop-node"
      data-state={node.state}
      title={`${label}${node.asn ? ` (${formatAsn(node.asn)})` : ""}${STATE_LABEL[node.state] ? ` — ${STATE_LABEL[node.state]}` : ""}`}
      className={cx(
        "rounded-md border-2 bg-surface px-2.5 py-1.5 text-center shadow-card",
        dim && "opacity-60",
        node.isSource && "bg-accent-soft",
      )}
      style={{ width: NODE_WIDTH, borderColor: color, borderStyle: node.state === "from" ? "dashed" : "solid" }}
    >
      <Handle type="target" position={Position.Left} isConnectable={false} className="!size-1.5 !border-0" style={{ background: color }} />
      <div className="mono truncate text-xs font-medium">{label}</div>
      <div className="mono truncate text-[11px] text-muted">{node.isSource ? "probe source" : node.asn ? formatAsn(node.asn) : node.ip ? "AS unknown" : "no reply"}</div>
      <div className="text-[10px] text-faint">{node.isSource ? "TTL 0" : `TTL ${node.ttl}`}</div>
      <Handle type="source" position={Position.Right} isConnectable={false} className="!size-1.5 !border-0" style={{ background: color }} />
    </div>
  );
});

const nodeTypes = { hop: HopNode };

/**
 * Hop graph with a deterministic layout (column per TTL, row per distinct
 * address). When `from` and `to` are given, the path being left is drawn in
 * red (dashed) and the path being taken in green; shared hops are blue.
 */
export function HopGraph(props: Props) {
  return (
    <ReactFlowProvider>
      <HopGraphInner {...props} />
    </ReactFlowProvider>
  );
}

function HopGraphInner({ paths, from = null, to = null, agentName, height }: Props) {
  const graph = useMemo(() => buildHopGraph(paths, { from, to }), [paths, from, to]);
  // Tall enough for the busiest TTL column; short single-route paths do not need more.
  const canvasHeight = height ?? Math.min(640, Math.max(240, maxNodesPerTtl(graph) * ROW_HEIGHT + 96));

  const { nodes, edges } = useMemo(() => {
    const flowNodes: HopFlowNode[] = graph.nodes.map((n) => ({
      id: n.id,
      type: "hop",
      position: { x: n.x, y: n.y },
      data: { node: n, label: n.isSource ? agentName : (n.ip ?? "* * *") },
      draggable: false,
      selectable: false,
      connectable: false,
    }));
    const flowEdges: Edge[] = graph.edges.map((e) => {
      const color = STATE_COLOR[e.state];
      return {
        id: e.id,
        source: e.source,
        target: e.target,
        selectable: false,
        focusable: false,
        markerEnd: { type: MarkerType.ArrowClosed, color, width: 14, height: 14 },
        style: {
          stroke: color,
          strokeWidth: e.state === "other" ? 1.25 : 2.25,
          strokeDasharray: e.inferred ? "2 4" : e.state === "from" ? "6 4" : undefined,
          opacity: e.inferred ? 0.4 : e.state === "other" ? 0.55 : 1,
        },
      };
    });
    return { nodes: flowNodes, edges: flowEdges };
  }, [graph, agentName]);

  // Controlled nodes must take the measured sizes back, or `useNodesInitialized` never
  // turns true and the view is never fitted.
  const [flowNodes, setFlowNodes, onNodesChange] = useNodesState<HopFlowNode>(nodes);
  useEffect(() => setFlowNodes(nodes), [nodes, setFlowNodes]);

  const diverge = divergingTtls(graph);
  const summary =
    `Hop graph with ${graph.nodes.length - 1} hops across ${graph.columns - 1} TTLs` +
    (diverge.length > 0 ? `; paths differ at TTL ${diverge.join(", ")}` : "");

  const hasInferred = graph.edges.some((e) => e.inferred);

  return (
    <div>
      <div className="mb-2 flex items-center justify-between gap-2">
        <p className="text-xs text-faint">Drag to pan; zoom with the buttons or a pinch.</p>
        <ZoomControls />
      </div>
      <div
        role="figure"
        aria-label={summary}
        data-testid="hop-graph"
        className="overflow-hidden rounded-md border border-line bg-surface-2"
        style={{ height: canvasHeight }}
      >
        <ReactFlow
          nodes={flowNodes}
          onNodesChange={onNodesChange}
          edges={edges}
          nodeTypes={nodeTypes}
          minZoom={0.1}
          maxZoom={1.5}
          // The page scrolls past the graph; zoom with the controls or a pinch instead.
          zoomOnScroll={false}
          preventScrolling={false}
          nodesDraggable={false}
          nodesConnectable={false}
          elementsSelectable={false}
          proOptions={{ hideAttribution: true }}
        >
          <FitView layout={nodes} />
          <Background gap={24} color="var(--line)" />
        </ReactFlow>
      </div>
      <Legend withHighlight={from !== null || to !== null} withInferred={hasInferred} />
    </div>
  );
}

function Legend({ withHighlight, withInferred }: { withHighlight: boolean; withInferred: boolean }) {
  const items: { color: string; label: string; dashed?: boolean; dotted?: boolean }[] = withHighlight
    ? [
        { color: "var(--path-from)", label: "Previous path", dashed: true },
        { color: "var(--path-to)", label: "New path" },
        { color: "var(--path-both)", label: "Shared hops" },
        { color: "var(--line-strong)", label: "Other paths" },
      ]
    : [{ color: "var(--path-both)", label: "Observed hops" }];
  if (withInferred) items.push({ color: "var(--text-muted)", label: "inferred (ECMP)", dotted: true });
  return (
    <ul className="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-xs text-muted" aria-label="Hop graph legend">
      {items.map((i) => (
        <li key={i.label} className="inline-flex items-center gap-1.5">
          <span
            aria-hidden="true"
            className="inline-block w-5"
            style={{ borderTop: `3px ${i.dotted ? "dotted" : i.dashed ? "dashed" : "solid"} ${i.color}` }}
          />
          {i.label}
        </li>
      ))}
    </ul>
  );
}

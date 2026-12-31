import { useEffect, useRef, useState } from "react";
import Box from "@mui/material/Box";
import Typography from "@mui/material/Typography";
import Stack from "@mui/material/Stack";
import { DataSet, Network } from "vis-network/standalone";

import { api, inTauri, type GraphEdge, type GraphNode } from "../api";
import { usePalette } from "../App";
import { typeColor } from "../theme";

interface GraphData {
  nodes: GraphNode[];
  edges: GraphEdge[];
}

// hub nodes reach ~2700 edges; touching all of them per hover froze the ui for
// seconds, so only the strongest few light up
const MAX_HIGHLIGHT_EDGES = 60;
// how many of the busiest nodes keep their label on permanently
const ALWAYS_LABELLED = 60;
// relation labels are drawn mid-edge, so on a hub whose edges all radiate from
// one point they stack into an unreadable pile. past this many, name the
// neighbouring nodes instead and leave the edges unlabelled.
const MAX_EDGE_LABELS = 12;
// drawing 5k labels at once is an unreadable smear, so detail arrives with zoom.
// steps are multiples of the fitted scale, not absolute — the graph's extent
// changes as it grows.
const LOD_STEPS: { zoom: number; minDegree: number }[] = [
  { zoom: 2, minDegree: 3 },
  { zoom: 5, minDegree: 2 },
  { zoom: Infinity, minDegree: 0 },
];

const mark = (phase: string, ms: number) =>
  console.log(`[graphperf] ${phase} ${ms.toFixed(1)}ms`);

export default function GraphPage({ active = true }: { active?: boolean }) {
  const { palette } = usePalette();
  const [data, setData] = useState<GraphData | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [detail, setDetail] = useState(LOD_STEPS[0].minDegree);
  const containerRef = useRef<HTMLDivElement>(null);
  const networkRef = useRef<Network | null>(null);
  const fittedRef = useRef(false);
  const requestedRef = useRef(false);

  // the page stays mounted from app start; don't pay for the graph until it's opened
  useEffect(() => {
    if (!inTauri() || !active || requestedRef.current) return;
    requestedRef.current = true;
    const t0 = performance.now();
    api
      .graphData()
      .then((d) => {
        mark("ipc_fetch", performance.now() - t0);
        setData(d);
      })
      .catch((e) => setError(String(e)));
  }, [active]);

  useEffect(() => {
    const container = containerRef.current;
    if (!data || !container || data.nodes.length === 0) return;

    const lit = { color: palette.accent, highlight: palette.accent, opacity: 1 };
    const dim = { color: palette.surface, highlight: palette.accent, opacity: 0.9 };

    const tBuild = performance.now();
    const degree = new Map<string, number>();
    const neighbours = new Map<string, string[]>();
    const link = (a: string, b: string) => {
      degree.set(a, (degree.get(a) ?? 0) + 1);
      const list = neighbours.get(a);
      if (list) list.push(b);
      else neighbours.set(a, [b]);
    };
    for (const e of data.edges) {
      link(e.from, e.to);
      link(e.to, e.from);
    }
    const deg = (id: string) => degree.get(id) ?? 0;

    const hubs = new Set(
      [...data.nodes]
        .sort((a, b) => deg(b.id) - deg(a.id))
        .slice(0, ALWAYS_LABELLED)
        .map((n) => n.id),
    );
    const labelOf = new Map(data.nodes.map((n) => [n.id, n.label]));

    const nodes = new DataSet(
      data.nodes.map((n) => {
        const color = typeColor(palette, n.group);
        const d = deg(n.id);
        return {
          id: n.id,
          // everything else stays unlabelled until you hover it or zoom in
          label: hubs.has(n.id) ? n.label : "",
          title: n.title || n.label,
          x: n.x ?? undefined,
          y: n.y ?? undefined,
          hidden: d < LOD_STEPS[0].minDegree,
          color: { background: color, border: color, highlight: { background: color, border: "#ffffff" } },
          font: {
            color: palette.text,
            size: 15,
            face: "ui-sans-serif",
            strokeWidth: 3,
            strokeColor: palette.base,
          },
          shape: "dot",
          size: 10 + Math.min(Math.sqrt(d) * 2.2, 22),
        };
      }),
    );

    const edges = new DataSet(
      data.edges.map((e, i) => ({
        id: `e${i}`,
        from: e.from,
        to: e.to,
        label: "",
        relLabel: e.label,
        value: e.value,
        color: dim,
        font: { color: palette.text, size: 12, strokeWidth: 4, strokeColor: palette.base, align: "middle" },
        arrows: { to: { enabled: true, scaleFactor: 0.5 } },
      })),
    );
    mark("dataset_build", performance.now() - tBuild);

    const tNet = performance.now();
    const network = new Network(
      container,
      { nodes, edges },
      {
        // positions come from the db; running physics here cost ~45s
        physics: false,
        layout: { improvedLayout: false },
        nodes: { borderWidth: 0, shadow: { enabled: false } },
        edges: { smooth: false },
        interaction: { hover: true, tooltipDelay: 120 },
      },
    );
    mark("network_ctor", performance.now() - tNet);

    let minDegree = LOD_STEPS[0].minDegree;
    let baseScale = 0;
    const applyLod = (next: number) => {
      if (next === minDegree) return;
      const updates: { id: string; hidden: boolean }[] = [];
      for (const n of data.nodes) {
        const d = deg(n.id);
        if (d < minDegree !== d < next) updates.push({ id: n.id, hidden: d < next });
      }
      minDegree = next;
      nodes.update(updates);
      setDetail(next);
    };
    network.on("zoom", () => {
      if (!baseScale) return;
      const ratio = network.getScale() / baseScale;
      applyLod(LOD_STEPS.find((s) => ratio < s.zoom)!.minDegree);
    });

    // strongest edges first so a capped highlight still shows the meaningful ones
    const topEdges = (nodeId: string): string[] => {
      const ids = network.getConnectedEdges(nodeId) as string[];
      if (ids.length <= MAX_HIGHLIGHT_EDGES) return ids;
      return ids
        .map((id) => ({ id, value: (edges.get(id) as { value?: number } | null)?.value ?? 0 }))
        .sort((a, b) => b.value - a.value)
        .slice(0, MAX_HIGHLIGHT_EDGES)
        .map((e) => e.id);
    };

    // focusing a node names it and its neighbours; everything else stays quiet
    const nameNeighbours = (nodeId: string, on: boolean) => {
      const ids = [nodeId, ...(neighbours.get(nodeId) ?? []).slice(0, MAX_HIGHLIGHT_EDGES)];
      nodes.update(
        ids.map((id) => ({ id, label: on || hubs.has(id) ? labelOf.get(id) ?? "" : "" })),
      );
    };

    // edge labels only for the focused node; click pins and raises edges to the front.
    // DataSet edits inside hover handlers desync vis's blur tracking, hence setTimeout(0).
    let pinned: string | null = null;
    let highlighted: string[] = [];
    let named: string | null = null;
    const focus = (nodeId: string) => {
      highlighted = topEdges(nodeId);
      const withLabels = highlighted.length <= MAX_EDGE_LABELS;
      edges.update(
        highlighted.map((id) => ({
          id,
          label: withLabels ? (edges.get(id) as { relLabel?: string } | null)?.relLabel ?? "" : "",
          color: lit,
        })),
      );
      named = nodeId;
      nameNeighbours(nodeId, true);
    };
    const unfocus = () => {
      edges.update(highlighted.map((id) => ({ id, label: "", color: dim })));
      highlighted = [];
      if (named) nameNeighbours(named, false);
      named = null;
    };
    const raiseAndShow = (nodeId: string) => {
      const ids = topEdges(nodeId);
      const withLabels = ids.length <= MAX_EDGE_LABELS;
      const items = ids
        .map((id) => edges.get(id))
        .filter((e): e is NonNullable<typeof e> => e !== null)
        .map((e) => ({ ...e, label: withLabels ? e.relLabel ?? "" : "", color: lit }));
      edges.remove(ids);
      edges.add(items);
      highlighted = ids;
      named = nodeId;
      nameNeighbours(nodeId, true);
    };

    network.on("hoverNode", (p: { node: string }) => {
      if (!pinned) setTimeout(() => focus(p.node), 0);
    });
    network.on("blurNode", () => {
      if (!pinned) setTimeout(() => unfocus(), 0);
    });
    network.on("selectNode", (p: { nodes: string[] }) => {
      if (pinned) unfocus();
      pinned = p.nodes[0];
      raiseAndShow(pinned);
    });
    network.on("deselectNode", () => {
      if (pinned) {
        unfocus();
        pinned = null;
      }
    });

    network.once("afterDrawing", () => {
      baseScale = network.getScale();
    });

    networkRef.current = network;
    fittedRef.current = false;
    return () => {
      network.destroy();
      networkRef.current = null;
    };
  }, [data, palette]);

  // created inside a hidden tab the canvas is 0×0 — re-measure on first show
  useEffect(() => {
    const network = networkRef.current;
    if (!active || !network) return;
    network.redraw();
    if (!fittedRef.current) {
      fittedRef.current = true;
      network.fit();
    }
  }, [active, data]);

  if (error) {
    return <Typography sx={{ p: 3 }}>Failed to load graph: {error}</Typography>;
  }
  if (data && data.nodes.length === 0) {
    return (
      <Typography sx={{ p: 3, color: "text.secondary" }}>
        No memories yet — run a sync to build your graph.
      </Typography>
    );
  }

  return (
    <Box sx={{ flex: 1, position: "relative", minHeight: 0, bgcolor: palette.base }}>
      <Box ref={containerRef} sx={{ height: "100%", width: "100%" }} />
      {!data && (
        <Typography sx={{ p: 3, color: "text.secondary", position: "absolute", top: 0 }}>
          Loading graph…
        </Typography>
      )}
      <Stack
        direction="row"
        spacing={2}
        sx={{
          position: "absolute",
          bottom: 12,
          left: 16,
          bgcolor: "background.paper",
          px: 1.5,
          py: 0.75,
          borderRadius: 2,
          opacity: 0.92,
          alignItems: "center",
        }}
      >
        {(["Person", "Topic", "Decision", "Task"] as const).map((k) => (
          <Stack key={k} direction="row" spacing={0.5} sx={{ alignItems: "center" }}>
            <Box sx={{ width: 10, height: 10, borderRadius: "50%", bgcolor: typeColor(palette, k) }} />
            <Typography variant="caption" sx={{ color: "text.secondary" }}>
              {k}
            </Typography>
          </Stack>
        ))}
        <Typography variant="caption" sx={{ color: "text.disabled" }}>
          {detail > 0 ? `zoom in for detail · showing ${detail}+ connections` : "showing everything"}
        </Typography>
      </Stack>
    </Box>
  );
}

import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import {
  forceCollide,
  forceLink,
  forceManyBody,
  forceSimulation,
  forceX,
  forceY,
  type Simulation,
  type SimulationLinkDatum,
  type SimulationNodeDatum,
} from 'd3-force';
import { IconReset, IconZoomIn, IconZoomOut } from './Icons';
import type { GraphEdgeKind, GraphNode, MemoryGraphResponse } from '../types';

interface MemoryGraphCanvasProps {
  graph: MemoryGraphResponse | null;
  loading: boolean;
  error: string | null;
  selectedId: string | null;
  activeProjectId?: string;
  onSelectNode: (id: string) => void;
  onFilterProject?: (projectId: string) => void;
  onRetry: () => void;
}

interface SimNode extends GraphNode, SimulationNodeDatum {
  x: number;
  y: number;
  vx?: number;
  vy?: number;
  r: number;
  anchorId: string;
}

interface SimLink extends SimulationLinkDatum<SimNode> {
  kind: GraphEdgeKind;
  weight: number;
  label: string;
  idx: number;
}

interface TopAnchor {
  id: string;
  projectId: string | null;
  label: string;
  count: number;
  x: number;
  y: number;
  w: number;
  h: number;
  midX: number;
  bottomY: number;
  waistX: number;
  waistY: number;
}

interface SecondaryAnchor {
  id: '__secondary__';
  lines: string[];
  count: number;
  x: number;
  y: number;
  w: number;
  h: number;
  attachX: number;
  attachY: number;
}

type ColorBy = 'type' | 'client';
type AnchorMode = 'project' | 'client';

interface GraphPalette {
  stage: string;
  anchorBar: string;
  anchorRibbon: string;
  secondaryBg: string;
  secondaryRibbon: string;
  edge: string;
  accent: string;
  accent2: string;
  error: string;
  purple: string;
  success: string;
  warn: string;
  muted: string;
  ink: string;
  ink2: string;
  rule: string;
  stroke: string;
  halo: string;
  nodePattern: string;
  nodeDecision: string;
  nodeArchitecture: string;
  nodeBugfix: string;
  nodePreference: string;
  nodeSummary: string;
}

interface RectBox {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

const CLIENT_LABELS: Record<string, string> = {
  antigravity: 'Antigravity',
  codex: 'Codex',
  'claude-code': 'Claude Code',
  opencode: 'OpenCode',
  mcp: 'MCP',
  ui: 'Manual UI',
};

const EDGE_STYLES: Record<
  GraphEdgeKind,
  { label: string; cssVar: string; dashed?: number[]; arrow?: boolean }
> = {
  supersedes: { label: 'Supersedes', cssVar: 'var(--color-accent)', arrow: true },
  same_file: { label: 'Shared files', cssVar: 'var(--graph-edge)' },
  same_session: { label: 'Same session', cssVar: 'var(--color-warn)' },
  semantic_similar: { label: 'Semantic >=72%', cssVar: 'var(--color-success)', dashed: [4, 3] },
  shared_tag: { label: 'Shared tags', cssVar: 'var(--color-muted)', dashed: [2, 3] },
};

const ALL_EDGE_KINDS: GraphEdgeKind[] = [
  'supersedes',
  'same_file',
  'same_session',
  'semantic_similar',
  'shared_tag',
];

function readGraphPalette(el: HTMLElement): GraphPalette {
  const probe = document.createElement('span');
  probe.style.position = 'fixed';
  probe.style.visibility = 'hidden';
  probe.style.pointerEvents = 'none';
  el.appendChild(probe);

  // Resolve CSS light-dark() / OKLCH custom properties into Canvas-ready color strings.
  const read = (name: string, fallback: string) => {
    probe.style.color = '';
    probe.style.color = `var(${name})`;
    const resolved = getComputedStyle(probe).color.trim();
    return resolved || fallback;
  };

  try {
    return {
      stage: read('--graph-stage', 'oklch(99.2% 0.003 85)'),
      anchorBar: read('--graph-anchor-bar', 'oklch(40% 0.065 152)'),
      anchorRibbon: read('--graph-anchor-ribbon', 'oklch(52% 0.068 152)'),
      secondaryBg: read('--graph-secondary-bg', 'oklch(95.5% 0.005 85)'),
      secondaryRibbon: read('--graph-secondary-ribbon', 'oklch(68% 0.032 82)'),
      edge: read('--graph-edge', 'oklch(32% 0.012 240)'),
      accent: read('--color-accent', 'oklch(54% 0.19 42)'),
      accent2: read('--color-accent-2', 'oklch(48% 0.14 252)'),
      error: read('--color-error', 'oklch(50% 0.18 26)'),
      purple: read('--color-purple', 'oklch(48% 0.16 305)'),
      success: read('--color-success', 'oklch(44% 0.13 152)'),
      warn: read('--color-warn', 'oklch(49% 0.14 68)'),
      muted: read('--color-muted', 'oklch(44% 0.012 78)'),
      ink: read('--color-ink', 'oklch(18% 0.012 75)'),
      ink2: read('--color-ink-2', 'oklch(32% 0.012 75)'),
      rule: read('--color-rule', 'oklch(76% 0.012 78)'),
      stroke: read('--graph-stroke', 'oklch(99.2% 0.003 85)'),
      halo: read('--graph-halo', 'oklch(99.2% 0.003 85 / 92%)'),
      nodePattern: read('--graph-node-pattern', 'oklch(54% 0.135 262)'),
      nodeDecision: read('--graph-node-decision', 'oklch(54% 0.145 302)'),
      nodeArchitecture: read('--graph-node-architecture', 'oklch(72% 0.105 84)'),
      nodeBugfix: read('--graph-node-bugfix', 'oklch(61% 0.125 28)'),
      nodePreference: read('--graph-node-preference', 'oklch(54% 0.075 205)'),
      nodeSummary: read('--graph-node-summary', 'oklch(56% 0.115 155)'),
    };
  } finally {
    probe.remove();
  }
}

function nodeColor(node: GraphNode, colorBy: ColorBy, palette: GraphPalette): string {
  if (colorBy === 'client') {
    switch (node.source_client) {
      case 'antigravity':
        return palette.nodePattern;
      case 'codex':
        return palette.nodeDecision;
      case 'claude-code':
        return palette.nodeBugfix;
      case 'opencode':
        return palette.nodeArchitecture;
      case 'mcp':
        return palette.nodePreference;
      default:
        return palette.nodeSummary;
    }
  }
  switch (node.memory_type) {
    case 'pattern':
      return palette.nodePattern;
    case 'decision':
      return palette.nodeDecision;
    case 'architecture':
      return palette.nodeArchitecture;
    case 'bugfix':
      return palette.nodeBugfix;
    case 'preference':
      return palette.nodePreference;
    case 'session_summary':
      return palette.nodeSummary;
    default:
      return palette.muted;
  }
}

function nodeNeedsDarkInteriorInk(node: GraphNode, colorBy: ColorBy): boolean {
  return (
    (colorBy === 'type' && node.memory_type === 'architecture') ||
    (colorBy === 'client' && node.source_client === 'opencode')
  );
}

function computeNodeRadius(node: GraphNode, maxDegree: number, maxRecalls: number): number {
  const degNorm = maxDegree > 0 ? node.degree / maxDegree : 0;
  const recNorm = maxRecalls > 0 ? Math.log2(1 + node.recall_count) / Math.log2(1 + maxRecalls) : 0;
  const score = degNorm * 0.65 + recNorm * 0.35;
  if (node.degree === 0 && node.recall_count === 0) return 4.2;
  if (score >= 0.56) return Math.min(34, 21 + (score - 0.56) * 30);
  if (score >= 0.25) return 9.5 + (score - 0.25) * 36;
  return 4.2 + score * 21;
}

function boxesOverlap(a: RectBox, b: RectBox, pad = 4): boolean {
  return !(
    a.x2 + pad < b.x1 ||
    a.x1 - pad > b.x2 ||
    a.y2 + pad < b.y1 ||
    a.y1 - pad > b.y2
  );
}

function wrapLines(
  ctx: CanvasRenderingContext2D,
  text: string,
  maxW: number,
  maxLines: number,
): string[] {
  const words = text.split(/\s+/).filter(Boolean);
  const lines: string[] = [];
  let cur = '';
  for (const w of words) {
    const test = cur ? `${cur} ${w}` : w;
    if (ctx.measureText(test).width <= maxW || !cur) {
      cur = test;
    } else {
      lines.push(cur);
      cur = w;
      if (lines.length === maxLines - 1) break;
    }
  }
  if (cur) lines.push(cur);
  if (lines.length > maxLines) lines.length = maxLines;
  return lines;
}

function rawAnchorKey(node: GraphNode, mode: AnchorMode): string {
  if (mode === 'project') {
    if (node.scope === 'global' || !node.project_name) return '__secondary__';
    return node.project_name;
  }
  if (node.source_client === 'mcp' || node.source_client === 'ui') return '__secondary__';
  return node.source_client;
}

export function MemoryGraphCanvas({
  graph,
  loading,
  error,
  selectedId,
  activeProjectId = '',
  onSelectNode,
  onFilterProject,
  onRetry,
}: MemoryGraphCanvasProps) {
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);

  const [anchorOverride, setAnchorOverride] = useState<{
    projectId: string;
    mode: AnchorMode;
  } | null>(null);
  const [colorBy, setColorBy] = useState<ColorBy>('type');
  const [enabledEdges, setEnabledEdges] = useState<Record<GraphEdgeKind, boolean>>({
    supersedes: true,
    same_file: true,
    same_session: true,
    semantic_similar: true,
    shared_tag: false,
  });
  const [showOrphans, setShowOrphans] = useState(true);
  const [hoveredNode, setHoveredNode] = useState<GraphNode | null>(null);
  const [focusedNodeId, setFocusedNodeId] = useState<string | null>(null);
  const [isDragging, setIsDragging] = useState(false);

  // Smart Anchors: default Projects on unfiltered view, auto-switch to AI Clients on single-project filter.
  const effectiveAnchorMode: AnchorMode =
    anchorOverride && anchorOverride.projectId === activeProjectId
      ? anchorOverride.mode
      : activeProjectId
        ? 'client'
        : 'project';

  const simRef = useRef<Simulation<SimNode, SimLink> | null>(null);
  const nodesRef = useRef<SimNode[]>([]);
  const linksRef = useRef<SimLink[]>([]);
  const anchorsRef = useRef<TopAnchor[]>([]);
  const secondaryRef = useRef<SecondaryAnchor | null>(null);
  const transformRef = useRef<{ x: number; y: number; k: number }>({ x: 0, y: 0, k: 1 });
  const paletteRef = useRef<GraphPalette | null>(null);
  const dragStateRef = useRef<{
    mode: 'none' | 'pan' | 'node';
    node: SimNode | null;
    startX: number;
    startY: number;
    lastX: number;
    lastY: number;
    moved: boolean;
  }>({
    mode: 'none',
    node: null,
    startX: 0,
    startY: 0,
    lastX: 0,
    lastY: 0,
    moved: false,
  });
  const hoveredIdRef = useRef<string | null>(null);
  const hoveredAnchorRef = useRef<string | null>(null);
  const focusedIdRef = useRef<string | null>(null);
  const selectedIdRef = useRef<string | null>(selectedId);
  const colorByRef = useRef<ColorBy>(colorBy);
  const drawRef = useRef<() => void>(() => {});
  const stageSizeRef = useRef<{ w: number; h: number }>({ w: 1120, h: 620 });

  const edgeCounts = useMemo(() => {
    const counts: Record<GraphEdgeKind, number> = {
      supersedes: 0,
      same_file: 0,
      same_session: 0,
      semantic_similar: 0,
      shared_tag: 0,
    };
    for (const e of graph?.edges ?? []) {
      counts[e.kind] = (counts[e.kind] ?? 0) + 1;
    }
    return counts;
  }, [graph]);

  const filteredData = useMemo(() => {
    if (!graph) return { nodes: [] as GraphNode[], links: [] as Array<{ source: string; target: string; kind: GraphEdgeKind; weight: number; label: string }> };
    const activeLinks = graph.edges.filter((e) => enabledEdges[e.kind]);
    const degreeMap = new Map<string, number>();
    for (const e of activeLinks) {
      degreeMap.set(e.source, (degreeMap.get(e.source) ?? 0) + 1);
      degreeMap.set(e.target, (degreeMap.get(e.target) ?? 0) + 1);
    }
    const visibleNodes = graph.nodes
      .map((n) => ({ ...n, degree: degreeMap.get(n.id) ?? 0 }))
      .filter((n) => showOrphans || n.degree > 0);
    const visibleSet = new Set(visibleNodes.map((n) => n.id));
    const visibleLinks = activeLinks.filter(
      (e) => visibleSet.has(e.source) && visibleSet.has(e.target),
    );
    return { nodes: visibleNodes, links: visibleLinks };
  }, [graph, enabledEdges, showOrphans]);

  const keyboardOrder = useMemo(
    () =>
      [...filteredData.nodes].sort(
        (a, b) =>
          b.degree - a.degree ||
          b.recall_count - a.recall_count ||
          a.title.localeCompare(b.title),
      ),
    [filteredData.nodes],
  );

  const focusedNode = useMemo(
    () => filteredData.nodes.find((n) => n.id === focusedNodeId) ?? null,
    [filteredData.nodes, focusedNodeId],
  );

  const legendEntries = useMemo(() => {
    const counts = new Map<string, number>();
    for (const n of filteredData.nodes) {
      const k = colorBy === 'client' ? n.source_client : n.memory_type;
      counts.set(k, (counts.get(k) ?? 0) + 1);
    }
    const colorMap: Record<string, string> =
      colorBy === 'client'
        ? {
            antigravity: 'var(--graph-node-pattern)',
            codex: 'var(--graph-node-decision)',
            'claude-code': 'var(--graph-node-bugfix)',
            opencode: 'var(--graph-node-architecture)',
            mcp: 'var(--graph-node-preference)',
            ui: 'var(--graph-node-summary)',
          }
        : {
            pattern: 'var(--graph-node-pattern)',
            decision: 'var(--graph-node-decision)',
            architecture: 'var(--graph-node-architecture)',
            bugfix: 'var(--graph-node-bugfix)',
            preference: 'var(--graph-node-preference)',
            session_summary: 'var(--graph-node-summary)',
          };
    return Array.from(counts.entries())
      .sort((a, b) => b[1] - a[1])
      .map(([key, count]) => ({
        key,
        label: colorBy === 'client' ? (CLIENT_LABELS[key] ?? key) : key.replace('_', ' '),
        count,
        color: colorMap[key] ?? 'var(--color-muted)',
      }));
  }, [filteredData.nodes, colorBy]);

  useEffect(() => {
    selectedIdRef.current = selectedId;
    colorByRef.current = colorBy;
    focusedIdRef.current = focusedNodeId;
    drawRef.current();
  }, [selectedId, colorBy, focusedNodeId]);

  useEffect(() => {
    const canvas = canvasRef.current;
    const stage = stageRef.current;
    if (!canvas || !stage) return;

    const refreshPalette = () => {
      paletteRef.current = readGraphPalette(stage);
      drawRef.current();
    };
    paletteRef.current = readGraphPalette(stage);

    const rect = stage.getBoundingClientRect();
    const W = Math.max(360, rect.width || 1120);
    const H = Math.max(440, rect.height || 620);
    stageSizeRef.current = { w: W, h: H };

    // 1. Compute top anchors (top 5 by volume) + bottom-left secondary anchor
    const counts = new Map<string, { count: number; projectId: string | null }>();
    for (const n of filteredData.nodes) {
      const key = rawAnchorKey(n, effectiveAnchorMode);
      const prev = counts.get(key);
      counts.set(key, {
        count: (prev?.count ?? 0) + 1,
        projectId: prev?.projectId ?? n.project_id,
      });
    }
    const topEntries = Array.from(counts.entries())
      .filter(([k]) => k !== '__secondary__')
      .sort((a, b) => b[1].count - a[1].count)
      .slice(0, 5);
    const topKeys = new Set(topEntries.map(([k]) => k));
    let secondaryCount = 0;
    for (const n of filteredData.nodes) {
      if (!topKeys.has(rawAnchorKey(n, effectiveAnchorMode))) {
        secondaryCount += 1;
      }
    }

    const totalTop = topEntries.reduce((sum, [, v]) => sum + v.count, 0) || 1;
    const padX = Math.max(28, W * 0.055);
    const usableW = Math.max(200, W - padX * 2);
    const slotW = topEntries.length > 0 ? usableW / topEntries.length : usableW;
    const anchors: TopAnchor[] = topEntries.map(([id, info], idx) => {
      const share = info.count / totalTop;
      const barW = Math.max(24, Math.min(slotW * 0.56, 26 + share * usableW * 0.42));
      const slotLeft = padX + idx * slotW;
      const x = slotLeft + Math.max(0, (slotW - barW - 76) * 0.3);
      return {
        id,
        projectId: info.projectId,
        label: effectiveAnchorMode === 'client' ? (CLIENT_LABELS[id] ?? id) : id,
        count: info.count,
        x,
        y: 16,
        w: barW,
        h: 15,
        midX: x + barW / 2,
        bottomY: 31,
        waistX: x + barW / 2,
        waistY: 64,
      };
    });
    const anchorById = new Map(anchors.map((a) => [a.id, a]));
    anchorsRef.current = anchors;

    const secondary: SecondaryAnchor | null =
      secondaryCount > 0
        ? {
            id: '__secondary__',
            lines:
              effectiveAnchorMode === 'project'
                ? ['Global &', 'other', 'projects']
                : ['MCP &', 'manual', 'entries'],
            count: secondaryCount,
            x: 20,
            y: H - 98,
            w: 112,
            h: 74,
            attachX: 132,
            attachY: H - 54,
          }
        : null;
    secondaryRef.current = secondary;

    // 2. Build simulation nodes with anchor-biased initial ellipse
    const maxDegree = filteredData.nodes.reduce((m, n) => Math.max(m, n.degree), 0);
    const maxRecalls = filteredData.nodes.reduce((m, n) => Math.max(m, n.recall_count), 0);
    const cx = W * 0.52;
    const cy = H * 0.52;
    const radX = Math.min(W * 0.41, 470);
    const radY = Math.min(H * 0.37, 245);

    const simNodes: SimNode[] = filteredData.nodes.map((n, i) => {
      const r = computeNodeRadius(n, maxDegree, maxRecalls);
      const rawKey = rawAnchorKey(n, effectiveAnchorMode);
      const anc = anchorById.get(rawKey);
      const anchorId = anc ? anc.id : '__secondary__';
      const angle = (i / Math.max(1, filteredData.nodes.length)) * Math.PI * 2;
      const ring = r >= 18 ? 0.22 + (i % 4) * 0.11 : 0.45 + (i % 5) * 0.12;
      let x = cx + Math.cos(angle) * radX * ring;
      let y = cy + Math.sin(angle) * radY * ring;
      if (anc) {
        x = x * 0.56 + anc.midX * 0.44;
      } else if (secondary) {
        x = cx - radX * (0.28 + (i % 3) * 0.14);
        y = cy + radY * (0.3 + (i % 3) * 0.14);
      }
      return { ...n, r, anchorId, x, y };
    });

    const simLinks: SimLink[] = filteredData.links.map((e, idx) => ({ ...e, idx }));
    nodesRef.current = simNodes;
    linksRef.current = simLinks;

    const clampToConstellation = () => {
      for (const n of nodesRef.current) {
        const ex = (n.x - cx) / (radX + 12);
        const ey = (n.y - cy) / (radY + 8);
        const mag = Math.hypot(ex, ey);
        // Gentle inward spring past 92% radius avoids hard rim shells while keeping bubbles framed.
        if (mag > 0.92) {
          const pull = Math.min(0.35, (mag - 0.92) * 0.45);
          n.x = n.x + (cx - n.x) * pull;
          n.y = n.y + (cy - n.y) * pull;
        }
        const minLeft = secondary && n.y > H - 122 ? 148 + n.r : 24 + n.r;
        n.x = Math.max(minLeft, Math.min(W - 24 - n.r, n.x));
        n.y = Math.max(76 + n.r, Math.min(H - 24 - n.r, n.y));
      }
    };

    const draw = () => {
      const c = canvasRef.current;
      if (!c) return;
      const ctx = c.getContext('2d');
      if (!ctx) return;

      const palette = paletteRef.current ?? readGraphPalette(stage);
      const dpr = window.devicePixelRatio || 1;
      const cssW = c.clientWidth || W;
      const cssH = c.clientHeight || H;
      if (c.width !== Math.round(cssW * dpr) || c.height !== Math.round(cssH * dpr)) {
        c.width = Math.round(cssW * dpr);
        c.height = Math.round(cssH * dpr);
      }

      ctx.save();
      ctx.scale(dpr, dpr);
      ctx.fillStyle = palette.stage;
      ctx.fillRect(0, 0, cssW, cssH);

      const t = transformRef.current;
      ctx.save();
      ctx.translate(t.x, t.y);
      ctx.scale(t.k, t.k);

      const activeSelectedId = selectedIdRef.current;
      const activeColorBy = colorByRef.current;
      const focalNodeId = hoveredIdRef.current ?? focusedIdRef.current ?? activeSelectedId;
      const focalAnchorId = hoveredAnchorRef.current;

      const neighborSet = new Set<string>();
      if (focalNodeId) {
        neighborSet.add(focalNodeId);
        for (const l of linksRef.current) {
          const s = typeof l.source === 'object' ? l.source.id : String(l.source);
          const tg = typeof l.target === 'object' ? l.target.id : String(l.target);
          if (s === focalNodeId) neighborSet.add(tg);
          if (tg === focalNodeId) neighborSet.add(s);
        }
      }

      const isNodeLit = (n: SimNode) => {
        if (focalAnchorId) return n.anchorId === focalAnchorId;
        if (focalNodeId) return neighborSet.has(n.id);
        return true;
      };

      const curAnchors = anchorsRef.current;
      const curAnchorMap = new Map(curAnchors.map((a) => [a.id, a]));
      const curSec = secondaryRef.current;
      const hasFocus = Boolean(focalNodeId || focalAnchorId);

      // Pass 1: Bundled curved Bezier ribbons from top anchor bars & bottom-left secondary box
      const slotCursor = new Map<string, number>();
      for (const n of nodesRef.current) {
        const lit = isNodeLit(n);
        const anc = curAnchorMap.get(n.anchorId);
        if (anc) {
          const slotIdx = slotCursor.get(anc.id) ?? 0;
          slotCursor.set(anc.id, slotIdx + 1);
          const frac = (slotIdx + 0.5) / Math.max(1, anc.count);
          const sx = anc.x + 2 + frac * Math.max(2, anc.w - 4);
          const sy = anc.bottomY;
          const cp1x = anc.waistX + (sx - anc.midX) * 0.28;
          const cp1y = anc.waistY + 24;
          const cp2x = n.x * 0.72 + anc.waistX * 0.28;
          const cp2y = Math.min(n.y - 28, anc.waistY + (n.y - anc.waistY) * 0.45);
          ctx.save();
          ctx.beginPath();
          ctx.moveTo(sx, sy);
          ctx.bezierCurveTo(cp1x, cp1y, cp2x, cp2y, n.x, n.y);
          ctx.strokeStyle = palette.anchorRibbon;
          ctx.lineWidth = (lit && hasFocus ? 1.35 : 0.85) / Math.max(0.75, t.k * 0.85);
          ctx.globalAlpha = hasFocus ? (lit ? 0.56 : 0.04) : 0.23;
          ctx.stroke();
          ctx.restore();
        } else if (curSec) {
          ctx.save();
          ctx.beginPath();
          ctx.moveTo(curSec.attachX, curSec.attachY);
          ctx.bezierCurveTo(curSec.attachX + 68, curSec.attachY + 6, n.x - 42, n.y + 32, n.x, n.y);
          ctx.strokeStyle = palette.secondaryRibbon;
          ctx.lineWidth = (lit && hasFocus ? 1.45 : 0.95) / Math.max(0.75, t.k * 0.85);
          ctx.globalAlpha = hasFocus ? (lit ? 0.62 : 0.04) : 0.3;
          ctx.stroke();
          ctx.restore();
        }
      }

      // Pass 2: Curved weighted inter-node edges
      for (const l of linksRef.current) {
        const src = l.source as SimNode;
        const dst = l.target as SimNode;
        if (src.x == null || dst.x == null) continue;
        const lit = focalAnchorId
          ? src.anchorId === focalAnchorId && dst.anchorId === focalAnchorId
          : focalNodeId
            ? src.id === focalNodeId || dst.id === focalNodeId
            : true;
        const style = EDGE_STYLES[l.kind];
        const dx = dst.x - src.x;
        const dy = dst.y - src.y;
        const curveSign = l.idx % 2 === 0 ? 1 : -1;
        const mx = (src.x + dst.x) / 2 - dy * 0.13 * curveSign;
        const my = (src.y + dst.y) / 2 + dx * 0.13 * curveSign;
        const isHeavy = l.weight >= 0.82 && (src.r >= 14 || dst.r >= 14);
        const strokeColor =
          l.kind === 'supersedes'
            ? palette.accent
            : l.kind === 'same_session'
              ? palette.warn
              : l.kind === 'semantic_similar'
                ? palette.success
                : palette.edge;

        ctx.save();
        ctx.beginPath();
        ctx.moveTo(src.x, src.y);
        ctx.quadraticCurveTo(mx, my, dst.x, dst.y);
        ctx.strokeStyle = strokeColor;
        ctx.lineWidth =
          (l.kind === 'supersedes' ? 2.4 : isHeavy ? 2.8 : 0.95) / Math.max(0.75, t.k * 0.85);
        if (style.dashed) ctx.setLineDash(style.dashed);
        ctx.globalAlpha = hasFocus
          ? lit
            ? isHeavy
              ? 0.72
              : 0.6
            : 0.04
          : isHeavy
            ? 0.4
            : 0.16;
        ctx.stroke();

        if (style.arrow) {
          const tx = dst.x - mx;
          const ty = dst.y - my;
          const len = Math.hypot(tx, ty);
          if (len > 10) {
            const rad = dst.r + 3;
            const ax = dst.x - (tx / len) * rad;
            const ay = dst.y - (ty / len) * rad;
            const ang = Math.atan2(ty, tx);
            ctx.setLineDash([]);
            ctx.fillStyle = strokeColor;
            ctx.beginPath();
            ctx.moveTo(ax, ay);
            ctx.lineTo(ax - 7 * Math.cos(ang - 0.45), ay - 7 * Math.sin(ang - 0.45));
            ctx.lineTo(ax - 7 * Math.cos(ang + 0.45), ay - 7 * Math.sin(ang + 0.45));
            ctx.closePath();
            ctx.fill();
          }
        }
        ctx.restore();
      }

      // Pass 3: Circular bubbles sorted small -> large so flagship hubs sit crisply on top
      const sortedNodes = [...nodesRef.current].sort((a, b) => a.r - b.r);
      for (const n of sortedNodes) {
        const col = nodeColor(n, activeColorBy, palette);
        const lit = isNodeLit(n);
        const isHighlighted =
          n.id === activeSelectedId || n.id === hoveredIdRef.current || n.id === focusedIdRef.current;
        const isMutedStatus = n.status === 'superseded' || n.status === 'archived';

        ctx.save();
        ctx.globalAlpha = hasFocus ? (lit ? (isMutedStatus ? 0.78 : 1) : 0.16) : isMutedStatus ? 0.78 : 1;

        if (n.status === 'pinned' && n.r >= 9) {
          ctx.beginPath();
          ctx.arc(n.x, n.y, n.r + 3.5, 0, Math.PI * 2);
          ctx.strokeStyle = palette.accent;
          ctx.lineWidth = 1.3;
          ctx.setLineDash([3, 3]);
          ctx.stroke();
          ctx.setLineDash([]);
        }

        ctx.beginPath();
        ctx.arc(n.x, n.y, n.r, 0, Math.PI * 2);
        if (isMutedStatus) {
          ctx.fillStyle = palette.stage;
          ctx.fill();
          ctx.strokeStyle = col;
          ctx.lineWidth = 1.8;
          ctx.stroke();
        } else {
          ctx.fillStyle = col;
          ctx.fill();
          ctx.strokeStyle = palette.stroke;
          ctx.lineWidth = n.r >= 16 ? 2 : 1.1;
          ctx.stroke();
        }

        if (isHighlighted) {
          ctx.beginPath();
          ctx.arc(n.x, n.y, n.r + 3, 0, Math.PI * 2);
          ctx.strokeStyle = palette.ink;
          ctx.lineWidth = 2;
          ctx.stroke();
        }
        ctx.restore();
      }

      // Pass 4: Top Anchor Bars & Labels
      for (const a of curAnchors) {
        const dimmed = Boolean(focalAnchorId && focalAnchorId !== a.id);
        ctx.save();
        ctx.globalAlpha = dimmed ? 0.32 : 1;
        ctx.fillStyle = palette.anchorBar;
        ctx.fillRect(a.x, a.y, a.w, a.h);
        ctx.font = '500 12.5px "Switzer", ui-sans-serif, system-ui, sans-serif';
        ctx.fillStyle = palette.ink2;
        ctx.textAlign = 'left';
        ctx.textBaseline = 'middle';
        const shortAnchor = a.label.length > 20 ? `${a.label.slice(0, 19)}…` : a.label;
        ctx.fillText(shortAnchor, a.x + a.w + 7, a.y + a.h / 2 + 0.5);
        ctx.restore();
      }

      // Pass 5: Bottom-left Secondary Source Box
      if (curSec) {
        const dimmed = Boolean(focalAnchorId && focalAnchorId !== '__secondary__');
        ctx.save();
        ctx.globalAlpha = dimmed ? 0.35 : 1;
        ctx.fillStyle = palette.secondaryBg;
        ctx.strokeStyle = palette.rule;
        ctx.lineWidth = 1;
        ctx.fillRect(curSec.x, curSec.y, curSec.w, curSec.h);
        ctx.strokeRect(curSec.x, curSec.y, curSec.w, curSec.h);
        ctx.font = '500 11px "Switzer", ui-sans-serif, system-ui, sans-serif';
        ctx.fillStyle = palette.ink2;
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        curSec.lines.forEach((ln, idx) => {
          ctx.fillText(ln, curSec.x + curSec.w / 2, curSec.y + 21 + idx * 15.5);
        });
        ctx.restore();
      }

      // Pass 6: Editorial Typography — centered inside qualifying hubs, haloed beside medium hubs (zero boxes)
      const placedBoxes: RectBox[] = [];
      const labelOrder = [...nodesRef.current].sort((a, b) => {
        const aTop = a.id === focalNodeId ? 1 : 0;
        const bTop = b.id === focalNodeId ? 1 : 0;
        if (aTop !== bTop) return bTop - aTop;
        return b.r - a.r;
      });

      for (const n of labelOrder) {
        const isFocal = n.id === focalNodeId;
        const lit = isNodeLit(n);
        if (!isFocal && !lit) continue;

        if (n.r >= 24 && n.status !== 'superseded' && n.status !== 'archived') {
          ctx.save();
          ctx.font = '500 10px "Switzer", ui-sans-serif, system-ui, sans-serif';
          const shortTitle = n.title.length > 34 ? `${n.title.slice(0, 32)}…` : n.title;
          const lines = wrapLines(ctx, shortTitle, n.r * 1.56, 3);
          const widest = Math.max(...lines.map((ln) => ctx.measureText(ln).width));
          const fitsInside = widest <= n.r * 1.62 && lines.length * 12 <= n.r * 1.55;
          if (fitsInside) {
            ctx.textAlign = 'center';
            ctx.textBaseline = 'middle';
            ctx.fillStyle = nodeNeedsDarkInteriorInk(n, activeColorBy)
              ? 'oklch(14% 0.01 75)'
              : 'oklch(99% 0.002 85)';
            const lineH = 12;
            const startY = n.y - ((lines.length - 1) * lineH) / 2;
            for (let idx = 0; idx < lines.length; idx += 1) {
              ctx.fillText(lines[idx], n.x, startY + idx * lineH);
            }
            placedBoxes.push({ x1: n.x - n.r, y1: n.y - n.r, x2: n.x + n.r, y2: n.y + n.r });
            ctx.restore();
            continue;
          }
          ctx.restore();
        }

        if (!isFocal && n.r < 11) continue;
        ctx.save();
        ctx.font = `${isFocal ? '500 11.5px' : '400 10.5px'} "Switzer", ui-sans-serif, system-ui, sans-serif`;
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        const shortLabel =
          isFocal && n.title.length > 44
            ? `${n.title.slice(0, 43)}…`
            : n.title.length > 30
              ? `${n.title.slice(0, 29)}…`
              : n.title;
        const lines = wrapLines(ctx, shortLabel, 134, 2);
        const maxW = Math.max(...lines.map((ln) => ctx.measureText(ln).width));
        const totalH = lines.length * 13;
        const ly = n.y - n.r - totalH / 2 - 4;
        const box: RectBox = {
          x1: n.x - maxW / 2,
          y1: ly - totalH / 2,
          x2: n.x + maxW / 2,
          y2: ly + totalH / 2,
        };
        if (!isFocal && (box.y1 < 50 || placedBoxes.some((o) => boxesOverlap(box, o, 4)))) {
          ctx.restore();
          continue;
        }
        placedBoxes.push(box);
        ctx.lineJoin = 'round';
        ctx.miterLimit = 2;
        ctx.strokeStyle = palette.halo;
        ctx.lineWidth = 4;
        ctx.fillStyle = isFocal ? palette.ink : palette.ink2;
        lines.forEach((ln, idx) => {
          const yPos = box.y1 + 6.5 + idx * 13;
          ctx.strokeText(ln, n.x, yPos);
          ctx.fillText(ln, n.x, yPos);
        });
        ctx.restore();
      }

      ctx.restore();
      ctx.restore();
    };

    drawRef.current = draw;

    simRef.current?.stop();
    const sim = forceSimulation<SimNode>(simNodes)
      .force(
        'link',
        forceLink<SimNode, SimLink>(simLinks)
          .id((d) => d.id)
          .distance((l) => (l.kind === 'supersedes' ? 78 : l.kind === 'same_file' ? 92 : 114))
          .strength((l) => Math.min(0.65, l.weight * 0.45)),
      )
      .force('charge', forceManyBody().strength(-110).distanceMax(280))
      .force(
        'collide',
        forceCollide<SimNode>((d) => d.r + (d.r >= 18 ? 11 : 4.5)),
      )
      .force(
        'x',
        forceX<SimNode>((d) => {
          const anc = anchorById.get(d.anchorId);
          return anc ? anc.midX : cx - radX * 0.42;
        }).strength(0.14),
      )
      .force(
        'y',
        forceY<SimNode>((d) => (d.anchorId === '__secondary__' ? cy + radY * 0.48 : cy)).strength(
          0.11,
        ),
      );

    sim.stop();
    for (let i = 0; i < 110; i += 1) {
      sim.tick();
      clampToConstellation();
    }
    transformRef.current = { x: 0, y: 0, k: 1 };
    sim.on('tick', () => {
      clampToConstellation();
      draw();
    });
    simRef.current = sim;
    draw();

    const ro = new ResizeObserver(() => draw());
    ro.observe(stage);

    const meta = document.querySelector('meta[name="color-scheme"]');
    const mo = meta ? new MutationObserver(refreshPalette) : null;
    if (meta && mo) {
      mo.observe(meta, { attributes: true, attributeFilter: ['content'] });
    }
    const mq =
      typeof window.matchMedia === 'function'
        ? window.matchMedia('(prefers-color-scheme: dark)')
        : null;
    mq?.addEventListener('change', refreshPalette);

    return () => {
      sim.stop();
      ro.disconnect();
      mo?.disconnect();
      mq?.removeEventListener('change', refreshPalette);
    };
  }, [filteredData, effectiveAnchorMode]);

  function screenToWorld(clientX: number, clientY: number): { wx: number; wy: number } {
    const canvas = canvasRef.current;
    if (!canvas) return { wx: 0, wy: 0 };
    const rect = canvas.getBoundingClientRect();
    const sx = clientX - rect.left;
    const sy = clientY - rect.top;
    const t = transformRef.current;
    return { wx: (sx - t.x) / t.k, wy: (sy - t.y) / t.k };
  }

  function findNodeAt(wx: number, wy: number): SimNode | null {
    for (let i = nodesRef.current.length - 1; i >= 0; i -= 1) {
      const n = nodesRef.current[i];
      if (Math.hypot(wx - n.x, wy - n.y) <= Math.max(8, n.r + 3)) {
        return n;
      }
    }
    return null;
  }

  function findAnchorAt(wx: number, wy: number): TopAnchor | SecondaryAnchor | null {
    for (const a of anchorsRef.current) {
      if (wx >= a.x - 4 && wx <= a.x + a.w + 110 && wy >= a.y - 4 && wy <= a.y + a.h + 6) {
        return a;
      }
    }
    const sec = secondaryRef.current;
    if (sec && wx >= sec.x && wx <= sec.x + sec.w && wy >= sec.y && wy <= sec.y + sec.h) {
      return sec;
    }
    return null;
  }

  function zoomBy(factor: number, clientX?: number, clientY?: number) {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    const sx = clientX !== undefined ? clientX - rect.left : rect.width / 2;
    const sy = clientY !== undefined ? clientY - rect.top : rect.height / 2;
    const t = transformRef.current;
    const nextK = Math.max(0.45, Math.min(3.0, t.k * factor));
    const ratio = nextK / t.k;
    transformRef.current = {
      x: sx - (sx - t.x) * ratio,
      y: sy - (sy - t.y) * ratio,
      k: nextK,
    };
    drawRef.current();
  }

  const zoomByRef = useRef(zoomBy);
  zoomByRef.current = zoomBy;
  const hasCanvas = !error && !loading && filteredData.nodes.length > 0;

  useEffect(() => {
    if (!hasCanvas) return;
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      zoomByRef.current(e.deltaY < 0 ? 1.12 : 0.89, e.clientX, e.clientY);
    };
    canvas.addEventListener('wheel', onWheel, { passive: false });
    return () => canvas.removeEventListener('wheel', onWheel);
  }, [hasCanvas]);

  function endDrag(
    target?: HTMLCanvasElement | null,
    pointerId?: number,
    allowSelect = false,
    clientX?: number,
    clientY?: number,
  ) {
    const ds = dragStateRef.current;
    if (ds.mode === 'node' && ds.node) {
      ds.node.fx = null;
      ds.node.fy = null;
      simRef.current?.alphaTarget(0);
      if (allowSelect && !ds.moved) {
        onSelectNode(ds.node.id);
      }
    } else if (
      allowSelect &&
      !ds.moved &&
      clientX !== undefined &&
      clientY !== undefined &&
      effectiveAnchorMode === 'project' &&
      onFilterProject
    ) {
      const { wx, wy } = screenToWorld(clientX, clientY);
      const anc = findAnchorAt(wx, wy);
      if (anc && 'projectId' in anc && anc.projectId) {
        onFilterProject(activeProjectId === anc.projectId ? '' : anc.projectId);
      }
    }
    dragStateRef.current = {
      mode: 'none',
      node: null,
      startX: 0,
      startY: 0,
      lastX: 0,
      lastY: 0,
      moved: false,
    };
    setIsDragging(false);
    if (target && pointerId !== undefined && target.hasPointerCapture(pointerId)) {
      target.releasePointerCapture(pointerId);
    }
  }

  function resetView() {
    transformRef.current = { x: 0, y: 0, k: 1 };
    drawRef.current();
  }

  function handleCanvasKeyDown(e: KeyboardEvent<HTMLCanvasElement>) {
    if (keyboardOrder.length === 0) return;
    const currentIdx = focusedNodeId
      ? keyboardOrder.findIndex((n) => n.id === focusedNodeId)
      : -1;

    if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
      e.preventDefault();
      const next = keyboardOrder[(currentIdx + 1) % keyboardOrder.length];
      setFocusedNodeId(next.id);
    } else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
      e.preventDefault();
      const prevIdx = currentIdx <= 0 ? keyboardOrder.length - 1 : currentIdx - 1;
      setFocusedNodeId(keyboardOrder[prevIdx].id);
    } else if (e.key === 'Home') {
      e.preventDefault();
      setFocusedNodeId(keyboardOrder[0].id);
    } else if (e.key === 'End') {
      e.preventDefault();
      setFocusedNodeId(keyboardOrder[keyboardOrder.length - 1].id);
    } else if (e.key === 'Enter' || e.key === ' ') {
      if (focusedNodeId) {
        e.preventDefault();
        onSelectNode(focusedNodeId);
      }
    } else if (e.key === '+' || e.key === '=') {
      e.preventDefault();
      zoomBy(1.22);
    } else if (e.key === '-') {
      e.preventDefault();
      zoomBy(0.82);
    } else if (e.key === '0') {
      e.preventDefault();
      resetView();
    }
  }

  const total = graph?.total ?? graph?.nodes.length ?? 0;
  const nodeCount = filteredData.nodes.length;
  const edgeCount = filteredData.links.length;
  const activeTooltipNode = hoveredNode ?? focusedNode;

  return (
    <section className="panel" aria-label="Memory knowledge graph">
      <div className="panel-header">
        <div className="head-actions">
          <fieldset className="seg-group" aria-label="Top anchor ribbons by">
            <button
              type="button"
              className="seg-btn"
              aria-pressed={effectiveAnchorMode === 'project'}
              onClick={() => setAnchorOverride({ projectId: activeProjectId, mode: 'project' })}
            >
              Anchors: Projects
            </button>
            <button
              type="button"
              className="seg-btn"
              aria-pressed={effectiveAnchorMode === 'client'}
              onClick={() => setAnchorOverride({ projectId: activeProjectId, mode: 'client' })}
            >
              Anchors: Clients
            </button>
          </fieldset>

          <fieldset className="seg-group" aria-label="Color nodes by">
            <button
              type="button"
              className="seg-btn"
              aria-pressed={colorBy === 'type'}
              onClick={() => setColorBy('type')}
            >
              Color: Type
            </button>
            <button
              type="button"
              className="seg-btn"
              aria-pressed={colorBy === 'client'}
              onClick={() => setColorBy('client')}
            >
              Color: Client
            </button>
          </fieldset>

          <label className="rim-check-label">
            <input
              type="checkbox"
              className="rim-check"
              checked={showOrphans}
              onChange={(e) => setShowOrphans(e.target.checked)}
            />
            Show unconnected
          </label>
        </div>

        <div className="head-actions">
          <span className="field-hint measure" role="status">
            {graph && !loading && !error
              ? `Showing ${nodeCount.toLocaleString()} of ${total.toLocaleString()} ${total === 1 ? 'result' : 'results'}, ${edgeCount.toLocaleString()} ${edgeCount === 1 ? 'edge' : 'edges'}`
              : null}
          </span>
          <button
            type="button"
            className="icon-btn"
            onClick={() => zoomBy(0.82)}
            aria-label="Zoom out graph"
            data-tooltip="Zoom out (-)"
          >
            <IconZoomOut size={14} />
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => zoomBy(1.22)}
            aria-label="Zoom in graph"
            data-tooltip="Zoom in (+)"
          >
            <IconZoomIn size={14} />
          </button>
          <button
            type="button"
            className="btn-subtle graph-ctrl-btn"
            onClick={resetView}
            data-tooltip="Reset zoom and center (0)"
          >
            <IconReset size={12} /> Reset
          </button>
        </div>
      </div>

      <div
        className="panel-header"
        style={{ background: 'var(--color-paper-3)', borderBottomColor: 'var(--color-rule-2)' }}
      >
        <div className="tag-row">
          <span className="field-hint">Connections:</span>
          {ALL_EDGE_KINDS.map((kind) => {
            const st = EDGE_STYLES[kind];
            const active = enabledEdges[kind];
            return (
              <button
                key={kind}
                type="button"
                className="btn-subtle"
                aria-pressed={active}
                onClick={() =>
                  setEnabledEdges((prev) => ({
                    ...prev,
                    [kind]: !prev[kind],
                  }))
                }
              >
                <span className="graph-swatch" style={{ background: st.cssVar }} />
                {st.label} ({edgeCounts[kind]})
              </button>
            );
          })}
        </div>
        <span className="field-hint">Hover anchor bars to isolate · Click bubble to inspect</span>
      </div>

      {error ? (
        <div className="panel-body">
          <div className="callout danger">
            <span role="alert">Graph error: {error}</span>
            <button type="button" className="btn btn-danger" onClick={onRetry}>
              Retry
            </button>
          </div>
        </div>
      ) : loading ? (
        <div className="panel-body" aria-busy="true">
          <div className="skeleton-row">
            <div className="skeleton-bar skeleton-bar--short" />
            <div className="skeleton-bar skeleton-bar--wide" />
          </div>
        </div>
      ) : filteredData.nodes.length === 0 ? (
        <div className="empty-state">
          <p>
            {graph?.nodes.length
              ? 'No connected memories with these edge settings. Turn on Show unconnected to see the loaded memories.'
              : 'No memories match the current query or filters.'}
          </p>
        </div>
      ) : (
        <div ref={stageRef} className="graph-stage">
          <canvas
            ref={canvasRef}
            tabIndex={0}
            role="img"
            aria-label={`Memory connection graph showing ${nodeCount} nodes and ${edgeCount} edges anchored by ${effectiveAnchorMode}. Use arrow keys to cycle nodes, Enter to inspect, plus or minus to zoom, 0 to reset.`}
            className={`graph-canvas${isDragging ? ' graph-canvas--dragging' : ''}`}
            onKeyDown={handleCanvasKeyDown}
            onBlur={() => setFocusedNodeId(null)}
            onPointerDown={(e) => {
              const { wx, wy } = screenToWorld(e.clientX, e.clientY);
              const hit = findNodeAt(wx, wy);
              e.currentTarget.setPointerCapture(e.pointerId);
              if (hit) {
                hit.fx = hit.x;
                hit.fy = hit.y;
                simRef.current?.alphaTarget(0.2).restart();
                dragStateRef.current = {
                  mode: 'node',
                  node: hit,
                  startX: e.clientX,
                  startY: e.clientY,
                  lastX: e.clientX,
                  lastY: e.clientY,
                  moved: false,
                };
              } else {
                dragStateRef.current = {
                  mode: 'pan',
                  node: null,
                  startX: e.clientX,
                  startY: e.clientY,
                  lastX: e.clientX,
                  lastY: e.clientY,
                  moved: false,
                };
              }
              setIsDragging(true);
            }}
            onPointerMove={(e) => {
              const ds = dragStateRef.current;
              if (ds.mode === 'node' && ds.node) {
                if (Math.hypot(e.clientX - ds.startX, e.clientY - ds.startY) > 4) {
                  ds.moved = true;
                }
                const { wx, wy } = screenToWorld(e.clientX, e.clientY);
                ds.node.fx = wx;
                ds.node.fy = wy;
                drawRef.current();
                return;
              }
              if (ds.mode === 'pan') {
                const dx = e.clientX - ds.lastX;
                const dy = e.clientY - ds.lastY;
                ds.lastX = e.clientX;
                ds.lastY = e.clientY;
                if (Math.hypot(e.clientX - ds.startX, e.clientY - ds.startY) > 4) {
                  ds.moved = true;
                }
                transformRef.current = {
                  ...transformRef.current,
                  x: transformRef.current.x + dx,
                  y: transformRef.current.y + dy,
                };
                drawRef.current();
                return;
              }
              const { wx, wy } = screenToWorld(e.clientX, e.clientY);
              const hit = findNodeAt(wx, wy);
              const anc = hit ? null : findAnchorAt(wx, wy);
              const nextHover = hit?.id ?? null;
              const nextAnc = anc?.id ?? null;
              if (nextHover !== hoveredIdRef.current || nextAnc !== hoveredAnchorRef.current) {
                hoveredIdRef.current = nextHover;
                hoveredAnchorRef.current = nextAnc;
                e.currentTarget.style.cursor = hit || anc ? 'pointer' : 'grab';
                setHoveredNode(hit);
                drawRef.current();
              }
            }}
            onPointerUp={(e) => endDrag(e.currentTarget, e.pointerId, true, e.clientX, e.clientY)}
            onPointerCancel={(e) => endDrag(e.currentTarget, e.pointerId, false)}
            onLostPointerCapture={(e) => endDrag(e.currentTarget, e.pointerId, false)}
          />

          <div className="visually-hidden" role="status">
            {focusedNode
              ? `${focusedNode.title}, ${focusedNode.source_client}, ${focusedNode.memory_type}, ${focusedNode.degree} connections. Press Enter to inspect.`
              : ''}
          </div>

          {activeTooltipNode ? (
            <div className="graph-tooltip">
              <div className="tag-row">
                <span className={`tag ${activeTooltipNode.source_client}`}>
                  {activeTooltipNode.source_client}
                </span>
                <span className="field-hint">{activeTooltipNode.memory_type}</span>
                {activeTooltipNode.recall_count > 0 ? (
                  <span className="kv-v kv-v--ok" style={{ fontSize: 'var(--text-xs)' }}>
                    {activeTooltipNode.recall_count}× recalled
                  </span>
                ) : null}
              </div>
              <strong style={{ fontSize: 'var(--text-sm)', color: 'var(--color-ink)' }}>
                {activeTooltipNode.title}
              </strong>
              <span className="field-hint">{activeTooltipNode.summary}</span>
            </div>
          ) : null}
        </div>
      )}

      {!error && !loading && filteredData.nodes.length > 0 ? (
        <div className="graph-legend" aria-hidden="true">
          <div className="graph-legend-row">
            {legendEntries.map((item) => (
              <span key={item.key} className="graph-legend-item">
                <span className="graph-swatch" style={{ background: item.color }} />
                <span>
                  {item.label} ({item.count})
                </span>
              </span>
            ))}
            <span className="graph-legend-item">
              <span className="graph-swatch graph-swatch--pinned" />
              <span>pinned</span>
            </span>
            <span className="graph-legend-item">
              <span className="graph-swatch graph-swatch--superseded" />
              <span>superseded</span>
            </span>
          </div>
          <div className="graph-legend-row">
            <span className="graph-legend-item">
              <span className="graph-line-key" style={{ background: 'var(--graph-edge)' }} />
              <span>Shared files, sessions &amp; semantic links</span>
            </span>
            <span className="graph-legend-item">
              <span
                className="graph-line-key"
                style={{ background: 'var(--graph-anchor-ribbon)' }}
              />
              <span>
                Bundled {effectiveAnchorMode === 'project' ? 'project' : 'client'} anchor streams
              </span>
            </span>
            <span className="graph-legend-item">
              <span
                className="graph-line-key"
                style={{ background: 'var(--graph-secondary-ribbon)' }}
              />
              <span>
                {effectiveAnchorMode === 'project'
                  ? 'Global & other projects'
                  : 'MCP & manual entries'}
              </span>
            </span>
          </div>
        </div>
      ) : null}
    </section>
  );
}

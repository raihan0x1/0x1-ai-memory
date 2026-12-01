import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import {
  forceCenter,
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
  onSelectNode: (id: string) => void;
  onRetry: () => void;
}

interface SimNode extends GraphNode, SimulationNodeDatum {
  x: number;
  y: number;
  vx?: number;
  vy?: number;
}

interface SimLink extends SimulationLinkDatum<SimNode> {
  kind: GraphEdgeKind;
  weight: number;
  label: string;
}

type ColorBy = 'type' | 'client';

interface GraphPalette {
  accent: string;
  accent2: string;
  error: string;
  purple: string;
  success: string;
  warn: string;
  muted: string;
  ink: string;
  ink2: string;
  paper: string;
  paper2: string;
  paper3: string;
  rule: string;
  gridDot: string;
}

interface RectBox {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

function readGraphPalette(el: HTMLElement): GraphPalette {
  const probe = document.createElement('span');
  probe.style.position = 'fixed';
  probe.style.visibility = 'hidden';
  probe.style.pointerEvents = 'none';
  el.appendChild(probe);

  const read = (name: string, fallback: string) => {
    probe.style.color = '';
    probe.style.color = `var(${name})`;
    const resolved = getComputedStyle(probe).color.trim();
    return resolved || fallback;
  };

  try {
    return {
      accent: read('--color-accent', 'oklch(72% 0.17 45)'),
      accent2: read('--color-accent-2', 'oklch(74% 0.12 250)'),
      error: read('--color-error', 'oklch(72% 0.15 27)'),
      purple: read('--color-purple', 'oklch(76% 0.14 305)'),
      success: read('--color-success', 'oklch(76% 0.13 150)'),
      warn: read('--color-warn', 'oklch(78% 0.14 75)'),
      muted: read('--color-muted', 'oklch(70% 0.012 80)'),
      ink: read('--color-ink', 'oklch(93% 0.010 80)'),
      ink2: read('--color-ink-2', 'oklch(82% 0.011 80)'),
      paper: read('--color-paper', 'oklch(14% 0.008 75)'),
      paper2: read('--color-paper-2', 'oklch(18.5% 0.009 75)'),
      paper3: read('--color-paper-3', 'oklch(11% 0.007 75)'),
      rule: read('--color-rule', 'oklch(29% 0.010 78)'),
      gridDot: read('--color-grid-dot', 'oklch(68% 0.010 78 / 16%)'),
    };
  } finally {
    probe.remove();
  }
}

const EDGE_STYLES: Record<
  GraphEdgeKind,
  { label: string; cssVar: string; paletteKey: keyof GraphPalette; dashed?: number[]; arrow?: boolean }
> = {
  supersedes: { label: 'Supersedes', cssVar: 'var(--color-accent)', paletteKey: 'accent', arrow: true },
  same_file: { label: 'Shared files', cssVar: 'var(--color-accent-2)', paletteKey: 'accent2' },
  same_session: { label: 'Same session', cssVar: 'var(--color-warn)', paletteKey: 'warn' },
  semantic_similar: { label: 'Semantic >=72%', cssVar: 'var(--color-success)', paletteKey: 'success', dashed: [5, 4] },
  shared_tag: { label: 'Shared tags', cssVar: 'var(--color-muted)', paletteKey: 'muted', dashed: [2, 3] },
};

const ALL_EDGE_KINDS: GraphEdgeKind[] = [
  'supersedes',
  'same_file',
  'same_session',
  'semantic_similar',
  'shared_tag',
];

function nodeColor(node: GraphNode, colorBy: ColorBy, palette: GraphPalette): string {
  if (colorBy === 'client') {
    switch (node.source_client) {
      case 'claude-code':
        return palette.accent;
      case 'codex':
        return palette.success;
      case 'antigravity':
        return palette.accent2;
      case 'opencode':
        return palette.purple;
      case 'mcp':
        return palette.warn;
      case 'ui':
        return palette.ink2;
      default:
        return palette.muted;
    }
  }
  switch (node.memory_type) {
    case 'decision':
      return palette.accent;
    case 'architecture':
      return palette.accent2;
    case 'bugfix':
      return palette.error;
    case 'preference':
      return palette.purple;
    case 'pattern':
      return palette.success;
    case 'session_summary':
      return palette.warn;
    default:
      return palette.muted;
  }
}

function nodeRadius(node: GraphNode): number {
  return 6 + Math.min(node.degree, 8) * 1.1;
}

function boxesOverlap(a: RectBox, b: RectBox, pad = 4): boolean {
  return !(
    a.x2 + pad < b.x1 ||
    a.x1 - pad > b.x2 ||
    a.y2 + pad < b.y1 ||
    a.y1 - pad > b.y2
  );
}

function computeFitTransform(
  nodes: SimNode[],
  width: number,
  height: number,
): { x: number; y: number; k: number } {
  if (nodes.length === 0) {
    return { x: width / 2, y: height / 2, k: 1 };
  }
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (const n of nodes) {
    const r = nodeRadius(n) + 18;
    if (n.x - r < minX) minX = n.x - r;
    if (n.x + r > maxX) maxX = n.x + r;
    if (n.y - r < minY) minY = n.y - r;
    if (n.y + r > maxY) maxY = n.y + r;
  }
  const spanX = Math.max(120, maxX - minX);
  const spanY = Math.max(120, maxY - minY);
  const k = Math.max(0.35, Math.min(1.25, Math.min((width - 72) / spanX, (height - 72) / spanY)));
  const midX = (minX + maxX) / 2;
  const midY = (minY + maxY) / 2;
  return {
    x: width / 2 - midX * k,
    y: height / 2 - midY * k,
    k,
  };
}

export function MemoryGraphCanvas({
  graph,
  loading,
  error,
  selectedId,
  onSelectNode,
  onRetry,
}: MemoryGraphCanvasProps) {
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);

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

  const simRef = useRef<Simulation<SimNode, SimLink> | null>(null);
  const nodesRef = useRef<SimNode[]>([]);
  const linksRef = useRef<SimLink[]>([]);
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
  const focusedIdRef = useRef<string | null>(null);
  const selectedIdRef = useRef<string | null>(selectedId);
  const colorByRef = useRef<ColorBy>(colorBy);
  const drawRef = useRef<() => void>(() => {});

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
    if (!graph) return { nodes: [] as SimNode[], links: [] as SimLink[] };
    const activeLinks = graph.edges.filter((e) => enabledEdges[e.kind]);
    const degreeMap = new Map<string, number>();
    for (const e of activeLinks) {
      degreeMap.set(e.source, (degreeMap.get(e.source) ?? 0) + 1);
      degreeMap.set(e.target, (degreeMap.get(e.target) ?? 0) + 1);
    }
    const visibleNodes = graph.nodes.filter(
      (n) => showOrphans || (degreeMap.get(n.id) ?? 0) > 0,
    );
    const visibleSet = new Set(visibleNodes.map((n) => n.id));
    const simNodes: SimNode[] = visibleNodes.map((n, i) => {
      const angle = (i / Math.max(1, visibleNodes.length)) * Math.PI * 2;
      const rad = 60 + (i % 5) * 28;
      return {
        ...n,
        degree: degreeMap.get(n.id) ?? 0,
        x: Math.cos(angle) * rad,
        y: Math.sin(angle) * rad,
      };
    });
    const simLinks: SimLink[] = activeLinks
      .filter((e) => visibleSet.has(e.source) && visibleSet.has(e.target))
      .map((e) => ({ ...e }));

    return { nodes: simNodes, links: simLinks };
  }, [graph, enabledEdges, showOrphans]);

  const keyboardOrder = useMemo(
    () => [...filteredData.nodes].sort((a, b) => b.degree - a.degree || a.title.localeCompare(b.title)),
    [filteredData.nodes],
  );

  const focusedNode = useMemo(
    () => filteredData.nodes.find((n) => n.id === focusedNodeId) ?? null,
    [filteredData.nodes, focusedNodeId],
  );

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
    const width = Math.max(320, rect.width);
    const height = Math.max(360, rect.height);

    nodesRef.current = filteredData.nodes;
    linksRef.current = filteredData.links;

    const draw = () => {
      const c = canvasRef.current;
      if (!c) return;
      const ctx = c.getContext('2d');
      if (!ctx) return;

      const palette = paletteRef.current ?? readGraphPalette(stage);
      const dpr = window.devicePixelRatio || 1;
      const cssW = c.clientWidth || width;
      const cssH = c.clientHeight || height;
      if (c.width !== Math.round(cssW * dpr) || c.height !== Math.round(cssH * dpr)) {
        c.width = Math.round(cssW * dpr);
        c.height = Math.round(cssH * dpr);
      }

      ctx.save();
      ctx.scale(dpr, dpr);
      ctx.clearRect(0, 0, cssW, cssH);

      const t = transformRef.current;

      // Subtle architectural dot grid
      const gridStep = 28 * t.k;
      if (gridStep >= 10) {
        ctx.fillStyle = palette.gridDot;
        const offX = ((t.x % gridStep) + gridStep) % gridStep;
        const offY = ((t.y % gridStep) + gridStep) % gridStep;
        for (let gx = offX; gx < cssW; gx += gridStep) {
          for (let gy = offY; gy < cssH; gy += gridStep) {
            ctx.fillRect(gx, gy, 1, 1);
          }
        }
      }

      ctx.save();
      ctx.translate(t.x, t.y);
      ctx.scale(t.k, t.k);

      const activeSelectedId = selectedIdRef.current;
      const activeColorBy = colorByRef.current;
      const focalId = hoveredIdRef.current ?? focusedIdRef.current ?? activeSelectedId;
      const neighborSet = new Set<string>();
      if (focalId) {
        neighborSet.add(focalId);
        for (const l of linksRef.current) {
          const s = typeof l.source === 'object' ? l.source.id : String(l.source);
          const tg = typeof l.target === 'object' ? l.target.id : String(l.target);
          if (s === focalId) neighborSet.add(tg);
          if (tg === focalId) neighborSet.add(s);
        }
      }

      // Pass 1: edges
      for (const l of linksRef.current) {
        const src = l.source as SimNode;
        const dst = l.target as SimNode;
        if (src.x == null || dst.x == null) continue;
        const touchingFocal = focalId ? src.id === focalId || dst.id === focalId : true;
        const style = EDGE_STYLES[l.kind];
        const edgeColor = palette[style.paletteKey];

        ctx.save();
        ctx.globalAlpha = focalId ? (touchingFocal ? 0.9 : 0.14) : 0.62;
        ctx.strokeStyle = edgeColor;
        ctx.lineWidth = (l.kind === 'supersedes' ? 1.8 : 1.15) / Math.max(0.7, t.k * 0.85);
        if (style.dashed) {
          ctx.setLineDash(style.dashed);
        }
        ctx.beginPath();
        ctx.moveTo(src.x, src.y);
        ctx.lineTo(dst.x, dst.y);
        ctx.stroke();

        if (style.arrow) {
          const dx = dst.x - src.x;
          const dy = dst.y - src.y;
          const len = Math.hypot(dx, dy);
          if (len > 12) {
            const rad = nodeRadius(dst) + 3;
            const ax = dst.x - (dx / len) * rad;
            const ay = dst.y - (dy / len) * rad;
            const ang = Math.atan2(dy, dx);
            ctx.setLineDash([]);
            ctx.fillStyle = edgeColor;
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

      // Pass 2: node bodies & focus rings
      for (const n of nodesRef.current) {
        const r = nodeRadius(n);
        const col = nodeColor(n, activeColorBy, palette);
        const isSelected = n.id === activeSelectedId;
        const isHovered = n.id === hoveredIdRef.current;
        const isKeyFocused = n.id === focusedIdRef.current;
        const inFocus = focalId ? neighborSet.has(n.id) : true;
        const isMutedStatus = n.status === 'superseded' || n.status === 'archived';

        ctx.save();
        ctx.globalAlpha = inFocus ? (isMutedStatus ? 0.72 : 1) : 0.22;

        if (n.status === 'pinned') {
          ctx.strokeStyle = palette.accent;
          ctx.lineWidth = 1.4;
          ctx.strokeRect(n.x - r - 3.5, n.y - r - 3.5, (r + 3.5) * 2, (r + 3.5) * 2);
        }

        ctx.beginPath();
        ctx.arc(n.x, n.y, r, 0, Math.PI * 2);
        if (isMutedStatus) {
          ctx.fillStyle = palette.paper2;
          ctx.fill();
          ctx.strokeStyle = col;
          ctx.lineWidth = 1.6;
          ctx.stroke();
        } else {
          ctx.fillStyle = col;
          ctx.fill();
        }

        if (isSelected || isHovered || isKeyFocused) {
          ctx.strokeStyle = palette.ink;
          ctx.lineWidth = 2;
          ctx.beginPath();
          ctx.arc(n.x, n.y, r + 2.5, 0, Math.PI * 2);
          ctx.stroke();
        }
        ctx.restore();
      }

      ctx.restore(); // back to CSS pixel space for crisp, collision-culled labels

      // Pass 3: screen-space label placement sorted by priority (zero collisions)
      ctx.font = '11px "Switzer", ui-sans-serif, system-ui, sans-serif';
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';

      const ordered = [...nodesRef.current].sort((a, b) => {
        const aTop =
          a.id === hoveredIdRef.current || a.id === focusedIdRef.current || a.id === activeSelectedId
            ? 1
            : 0;
        const bTop =
          b.id === hoveredIdRef.current || b.id === focusedIdRef.current || b.id === activeSelectedId
            ? 1
            : 0;
        if (aTop !== bTop) return bTop - aTop;
        const aFocus = focalId && neighborSet.has(a.id) ? 1 : 0;
        const bFocus = focalId && neighborSet.has(b.id) ? 1 : 0;
        if (aFocus !== bFocus) return bFocus - aFocus;
        return b.degree - a.degree;
      });

      const placedBoxes: RectBox[] = [];
      const zoomedOutCrowded = nodesRef.current.length > 35 && t.k < 0.65;

      for (const n of ordered) {
        const isSelected = n.id === activeSelectedId;
        const isHovered = n.id === hoveredIdRef.current;
        const isKeyFocused = n.id === focusedIdRef.current;
        const highlighted = isSelected || isHovered || isKeyFocused;
        const inFocus = focalId ? neighborSet.has(n.id) : true;
        if (!highlighted && !inFocus) continue;
        if (!highlighted && zoomedOutCrowded && n.degree < 2) continue;

        const sx = n.x * t.k + t.x;
        const sy = n.y * t.k + t.y;
        const sr = nodeRadius(n) * t.k;
        const label =
          highlighted && n.title.length > 42
            ? `${n.title.slice(0, 41)}...`
            : n.title.length > 28
              ? `${n.title.slice(0, 27)}...`
              : n.title;
        const textW = ctx.measureText(label).width;
        const padX = 5;
        const boxH = 18;
        const top = sy + sr + 5;
        const box: RectBox = {
          x1: sx - textW / 2 - padX,
          y1: top,
          x2: sx + textW / 2 + padX,
          y2: top + boxH,
        };

        if (!highlighted) {
          if (box.x1 < 6 || box.x2 > cssW - 6 || box.y1 < 6 || box.y2 > cssH - 36) {
            continue;
          }
          if (placedBoxes.some((other) => boxesOverlap(box, other, 6))) {
            continue;
          }
        }
        placedBoxes.push(box);

        ctx.save();
        ctx.globalAlpha = highlighted ? 0.98 : 0.92;
        ctx.fillStyle = palette.paper2;
        ctx.fillRect(box.x1, box.y1, box.x2 - box.x1, boxH);
        ctx.strokeStyle = highlighted ? palette.ink : palette.rule;
        ctx.lineWidth = 1;
        ctx.strokeRect(box.x1, box.y1, box.x2 - box.x1, boxH);
        ctx.globalAlpha = 1;
        ctx.fillStyle = highlighted ? palette.ink : palette.ink2;
        ctx.fillText(label, sx, top + boxH / 2 + 0.5);
        ctx.restore();
      }

      ctx.restore();
    };

    drawRef.current = draw;

    simRef.current?.stop();
    const sim = forceSimulation<SimNode>(filteredData.nodes)
      .force(
        'link',
        forceLink<SimNode, SimLink>(filteredData.links)
          .id((d) => d.id)
          .distance((l) => (l.kind === 'supersedes' ? 84 : l.kind === 'same_file' ? 98 : 124))
          .strength((l) => Math.min(0.85, l.weight * 0.65)),
      )
      .force('charge', forceManyBody().strength(-230).distanceMax(440))
      .force(
        'collide',
        forceCollide<SimNode>((d) => nodeRadius(d) + 20),
      )
      .force('x', forceX(0).strength(0.06))
      .force('y', forceY(0).strength(0.06))
      .force('center', forceCenter(0, 0));

    sim.stop();
    sim.tick(120);
    transformRef.current = computeFitTransform(filteredData.nodes, width, height);
    sim.on('tick', draw);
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
  }, [filteredData]);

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
      const r = nodeRadius(n) + 5;
      if (Math.hypot(wx - n.x, wy - n.y) <= r) {
        return n;
      }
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
    const nextK = Math.max(0.25, Math.min(3.5, t.k * factor));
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

  function endDrag(target?: HTMLCanvasElement | null, pointerId?: number, allowSelect = false) {
    const ds = dragStateRef.current;
    if (ds.mode === 'node' && ds.node) {
      ds.node.fx = null;
      ds.node.fy = null;
      simRef.current?.alphaTarget(0);
      if (allowSelect && !ds.moved) {
        onSelectNode(ds.node.id);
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
    const stage = stageRef.current;
    if (!stage) return;
    const rect = stage.getBoundingClientRect();
    transformRef.current = computeFitTransform(nodesRef.current, rect.width, rect.height);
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

  const legendEntries: Array<[string, string]> =
    colorBy === 'client'
      ? [
          ['claude-code', 'var(--color-accent)'],
          ['codex', 'var(--color-success)'],
          ['antigravity', 'var(--color-accent-2)'],
          ['opencode', 'var(--color-purple)'],
          ['mcp', 'var(--color-warn)'],
          ['ui', 'var(--color-ink-2)'],
        ]
      : [
          ['decision', 'var(--color-accent)'],
          ['architecture', 'var(--color-accent-2)'],
          ['bugfix', 'var(--color-error)'],
          ['pattern', 'var(--color-success)'],
          ['preference', 'var(--color-purple)'],
          ['session_summary', 'var(--color-warn)'],
        ];

  const total = graph?.total ?? graph?.nodes.length ?? 0;
  const nodeCount = filteredData.nodes.length;
  const edgeCount = filteredData.links.length;
  const activeTooltipNode = hoveredNode ?? focusedNode;

  return (
    <section className="panel" aria-label="Memory knowledge graph">
      <div className="panel-header">
        <div className="head-actions">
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
              ? `Showing ${nodeCount.toLocaleString()} of ${total.toLocaleString()} ${total === 1 ? 'result' : 'results'} · ${edgeCount.toLocaleString()} ${edgeCount === 1 ? 'edge' : 'edges'}`
              : null}
          </span>
          <fieldset className="seg-group" aria-label="Graph zoom controls">
            <button
              type="button"
              className="seg-btn graph-ctrl-btn"
              onClick={() => zoomBy(0.82)}
              aria-label="Zoom out graph"
              title="Zoom out (-)"
            >
              <IconZoomOut size={13} />
              <span className="measure" aria-hidden="true">−</span>
            </button>
            <button
              type="button"
              className="seg-btn graph-ctrl-btn"
              onClick={() => zoomBy(1.22)}
              aria-label="Zoom in graph"
              title="Zoom in (+)"
            >
              <IconZoomIn size={13} />
              <span className="measure" aria-hidden="true">+</span>
            </button>
          </fieldset>
          <button
            type="button"
            className="btn-subtle graph-ctrl-btn"
            onClick={resetView}
            title="Reset zoom and center (0)"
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
          <span className="field-hint">Edges:</span>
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
            aria-label={`Memory connection graph showing ${nodeCount} nodes and ${edgeCount} edges. Use arrow keys to cycle nodes, Enter to inspect, plus or minus to zoom, 0 to reset.`}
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
                simRef.current?.alphaTarget(0.25).restart();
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
              const nextHover = hit?.id ?? null;
              if (nextHover !== hoveredIdRef.current) {
                hoveredIdRef.current = nextHover;
                setHoveredNode(hit);
                drawRef.current();
              }
            }}
            onPointerUp={(e) => endDrag(e.currentTarget, e.pointerId, true)}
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
                  <span className="field-hint measure">{activeTooltipNode.recall_count}x recalled</span>
                ) : null}
              </div>
              <strong style={{ fontSize: 'var(--text-sm)' }}>{activeTooltipNode.title}</strong>
              <span className="field-hint">{activeTooltipNode.summary}</span>
            </div>
          ) : null}
        </div>
      )}

      {!error && !loading && filteredData.nodes.length > 0 ? (
        <div className="graph-legend" aria-hidden="true">
          {legendEntries.map(([name, color]) => (
            <span key={name} className="graph-legend-item">
              <span className="graph-swatch" style={{ background: color }} />
              {name}
            </span>
          ))}
          <span className="graph-legend-item">
            <span className="graph-swatch graph-swatch--pinned" />
            pinned
          </span>
          <span className="graph-legend-item">
            <span className="graph-swatch graph-swatch--superseded" />
            superseded
          </span>
        </div>
      ) : null}
    </section>
  );
}

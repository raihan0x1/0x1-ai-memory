import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { api, formatLocalTime, formatUtcTime } from '../api';
import {
  IconCheck,
  IconClose,
  IconCopy,
  IconFile,
  IconGraph,
  IconLink,
  IconPin,
  IconTag,
  IconTimeline,
} from './Icons';
import { RimSelect } from './RimSelect';
import type { MemoryContextResponse, MemoryHit, NeighborLink } from '../types';

interface MemoryInspectorDrawerProps {
  memoryId: string | null;
  onClose: () => void;
  onSelectMemory: (id: string) => void;
  onFilterTag?: (tag: string) => void;
  onFilterFile?: (file: string) => void;
  onMutated: () => Promise<void>;
}

type InspectorTab = 'details' | 'timeline' | 'connections';

const EDGE_KIND_LABELS: Record<string, string> = {
  supersedes: 'Supersedes',
  same_file: 'Shared file',
  same_session: 'Same session',
  shared_tag: 'Shared tag',
  semantic_similar: 'Semantic',
};

const INSPECTOR_TABS: InspectorTab[] = ['details', 'timeline', 'connections'];

const EDGE_COLORS: Record<string, string> = {
  supersedes: 'var(--color-accent)',
  same_file: 'var(--color-accent-2)',
  same_session: 'var(--color-warn)',
  semantic_similar: 'var(--color-success)',
  shared_tag: 'var(--color-muted)',
};

function parseCsvList(raw: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const part of raw.split(',')) {
    const trimmed = part.trim();
    if (trimmed && !seen.has(trimmed)) {
      seen.add(trimmed);
      out.push(trimmed);
    }
  }
  return out;
}

function LocalNeighborSvg({
  centerTitle,
  neighbors,
  onSelectMemory,
}: {
  centerTitle: string;
  neighbors: NeighborLink[];
  onSelectMemory: (id: string) => void;
}) {
  const shown = neighbors.slice(0, 8);
  const w = 520;
  const h = 276;
  const cx = w / 2;
  const cy = h / 2;
  const rx = 172;
  const ry = 94;

  return (
    <div className="neighbor-svg-box" style={{ background: 'var(--graph-stage)' }}>
      <svg
        viewBox={`0 0 ${w} ${h}`}
        width="100%"
        height="248"
        role="img"
        aria-label="1-hop local memory neighborhood graph"
      >
        <defs>
          <marker
            id="rim-arrow"
            viewBox="0 0 8 8"
            refX="7"
            refY="4"
            markerWidth="6"
            markerHeight="6"
            orient="auto-start-reverse"
          >
            <path d="M 0 1 L 7 4 L 0 7 z" fill="var(--color-accent)" />
          </marker>
        </defs>

        {shown.map((link, idx) => {
          const angle = (idx / Math.max(1, shown.length)) * Math.PI * 2 - Math.PI / 2;
          const nx = cx + Math.cos(angle) * rx;
          const ny = cy + Math.sin(angle) * ry;
          const stroke = EDGE_COLORS[link.edge_kind] ?? 'var(--graph-edge)';
          const isSup = link.edge_kind === 'supersedes';
          const sx = link.direction === 'incoming' ? nx : cx;
          const sy = link.direction === 'incoming' ? ny : cy;
          const tx = link.direction === 'incoming' ? cx : nx;
          const ty = link.direction === 'incoming' ? cy : ny;
          const dx = tx - sx;
          const dy = ty - sy;
          const dist = Math.hypot(dx, dy) || 1;
          const startPad = link.direction === 'incoming' ? 18 : 30;
          const endPad = link.direction === 'incoming' ? 32 : 20;
          const x1 = sx + (dx / dist) * startPad;
          const y1 = sy + (dy / dist) * startPad;
          const x2 = tx - (dx / dist) * endPad;
          const y2 = ty - (dy / dist) * endPad;
          const mx = (x1 + x2) / 2 - dy * 0.12;
          const my = (y1 + y2) / 2 + dx * 0.12;
          return (
            <path
              key={`${link.memory.id}-${link.edge_kind}-${link.direction}-${link.label}`}
              d={`M ${x1.toFixed(1)} ${y1.toFixed(1)} Q ${mx.toFixed(1)} ${my.toFixed(1)} ${x2.toFixed(1)} ${y2.toFixed(1)}`}
              fill="none"
              stroke={stroke}
              strokeWidth={isSup ? 2.1 : 1.3}
              strokeDasharray={link.edge_kind === 'semantic_similar' ? '4 3' : undefined}
              markerEnd={isSup ? 'url(#rim-arrow)' : undefined}
              opacity={0.72}
            />
          );
        })}

        {shown.map((link, idx) => {
          const angle = (idx / Math.max(1, shown.length)) * Math.PI * 2 - Math.PI / 2;
          const nx = cx + Math.cos(angle) * rx;
          const ny = cy + Math.sin(angle) * ry;
          const shortTitle =
            link.memory.title.length > 20
              ? `${link.memory.title.slice(0, 19)}…`
              : link.memory.title;
          const fill = EDGE_COLORS[link.edge_kind] ?? 'var(--graph-node-pattern)';
          const labelY = ny < cy ? ny - 23 : ny + 28;
          return (
            <a
              key={`node-${link.memory.id}-${link.edge_kind}-${link.direction}-${link.label}`}
              href={`#memory-${link.memory.id}`}
              style={{ cursor: 'pointer' }}
              onClick={(e) => {
                e.preventDefault();
                onSelectMemory(link.memory.id);
              }}
            >
              <title>{`${link.memory.title} (${EDGE_KIND_LABELS[link.edge_kind] ?? link.edge_kind}: ${link.label})`}</title>
              <circle
                cx={nx}
                cy={ny}
                r={15}
                fill={fill}
                stroke="var(--graph-stage)"
                strokeWidth={2}
              />
              <text
                x={nx}
                y={labelY}
                textAnchor="middle"
                fill="var(--color-ink-2)"
                fontSize="10"
                fontFamily="var(--font-body)"
              >
                {shortTitle}
              </text>
            </a>
          );
        })}

        <g>
          <circle
            cx={cx}
            cy={cy}
            r={28}
            fill="var(--color-accent)"
            stroke="var(--graph-stage)"
            strokeWidth={2.5}
          />
          <text
            x={cx}
            y={cy + 3.5}
            textAnchor="middle"
            fill="var(--color-accent-ink)"
            fontSize="10"
            fontWeight="600"
            fontFamily="var(--font-body)"
          >
            {centerTitle.length > 14 ? `${centerTitle.slice(0, 13)}…` : centerTitle}
          </text>
        </g>
      </svg>
      {neighbors.length > shown.length ? (
        <p className="field-hint" style={{ marginTop: 'var(--space-2xs)' }}>
          Showing top {shown.length} of {neighbors.length} links in preview — all {neighbors.length}{' '}
          listed below.
        </p>
      ) : null}
    </div>
  );
}

export function MemoryInspectorDrawer({
  memoryId,
  onClose,
  onSelectMemory,
  onFilterTag,
  onFilterFile,
  onMutated,
}: MemoryInspectorDrawerProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const isOpen = Boolean(memoryId);
  const isOpenRef = useRef(isOpen);
  isOpenRef.current = isOpen;
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const [tab, setTab] = useState<InspectorTab>('details');
  const [isEditing, setIsEditing] = useState(false);
  const [copiedContent, setCopiedContent] = useState(false);
  const copyTimerRef = useRef<number | undefined>(undefined);
  const [ctx, setCtx] = useState<MemoryContextResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [editTitle, setEditTitle] = useState('');
  const [editSummary, setEditSummary] = useState('');
  const [editContent, setEditContent] = useState('');
  const [editTags, setEditTags] = useState('');
  const [editFiles, setEditFiles] = useState('');
  const [saving, setSaving] = useState(false);
  const [saveNotice, setSaveNotice] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [supersedeOpen, setSupersedeOpen] = useState(false);
  const [supersedeCandidates, setSupersedeCandidates] = useState<MemoryHit[]>([]);
  const [supersedeTarget, setSupersedeTarget] = useState('');
  const [pendingDiscardAction, setPendingDiscardAction] = useState<
    { type: 'close' } | { type: 'select'; id: string } | null
  >(null);
  const tabRefs = useRef<Record<InspectorTab, HTMLButtonElement | null>>({
    details: null,
    timeline: null,
    connections: null,
  });

  const mem = ctx?.memory;
  const isDirty = Boolean(
    mem &&
      (editTitle !== mem.title ||
        editSummary !== mem.summary ||
        editContent !== mem.content ||
        editTags !== mem.tags.join(', ') ||
        editFiles !== mem.files.join(', ')),
  );
  const isDirtyRef = useRef(isDirty);
  isDirtyRef.current = isDirty;

  useEffect(() => () => window.clearTimeout(copyTimerRef.current), []);

  useEffect(() => {
    setIsEditing(false);
    setCopiedContent(false);
    if (!memoryId) {
      setCtx(null);
      setEditTitle('');
      setEditSummary('');
      setEditContent('');
      setEditTags('');
      setEditFiles('');
      setError(null);
      setSaveNotice(null);
      setConfirmDelete(false);
      setSupersedeOpen(false);
      setPendingDiscardAction(null);
      return;
    }
    let cancelled = false;
    setLoading(true);
    setError(null);
    setSaveNotice(null);
    setConfirmDelete(false);
    setSupersedeOpen(false);
    setSupersedeTarget('');
    setPendingDiscardAction(null);

    api
      .memoryContext(memoryId)
      .then((res) => {
        if (cancelled) return;
        setCtx(res);
        setEditTitle(res.memory.title);
        setEditSummary(res.memory.summary);
        setEditContent(res.memory.content);
        setEditTags(res.memory.tags.join(', '));
        setEditFiles(res.memory.files.join(', '));
      })
      .catch((e) => {
        if (!cancelled) {
          setError(e instanceof Error ? e.message : 'Failed to load memory details');
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [memoryId]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (isOpen && !dialog.open) {
      dialog.showModal();
    } else if (!isOpen && dialog.open) {
      dialog.close();
    }
  }, [isOpen]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    const handleCancel = (e: Event) => {
      if (isDirtyRef.current) {
        e.preventDefault();
        setPendingDiscardAction({ type: 'close' });
      }
    };
    const handleClose = () => {
      dialog.returnValue = '';
      if (isOpenRef.current) onCloseRef.current();
    };
    dialog.addEventListener('cancel', handleCancel);
    dialog.addEventListener('close', handleClose);

    // Fallback light-dismiss when native `closedby="any"` is unsupported (Safari)
    let cleanupFallback = () => {};
    if (!('closedBy' in HTMLDialogElement.prototype)) {
      const outside = (e: PointerEvent) => {
        if (e.target !== dialog) return false;
        const r = dialog.getBoundingClientRect();
        return (
          e.clientX < r.left ||
          e.clientX > r.right ||
          e.clientY < r.top ||
          e.clientY > r.bottom
        );
      };
      let pressedOutside = false;
      const onDown = (e: PointerEvent) => {
        pressedOutside = outside(e);
      };
      const onUp = (e: PointerEvent) => {
        if (pressedOutside && outside(e)) {
          if (isDirtyRef.current) {
            setPendingDiscardAction({ type: 'close' });
          } else {
            dialog.close();
          }
        }
      };
      dialog.addEventListener('pointerdown', onDown);
      dialog.addEventListener('pointerup', onUp);
      cleanupFallback = () => {
        dialog.removeEventListener('pointerdown', onDown);
        dialog.removeEventListener('pointerup', onUp);
      };
    }

    return () => {
      dialog.removeEventListener('cancel', handleCancel);
      dialog.removeEventListener('close', handleClose);
      cleanupFallback();
    };
  }, []);

  function requestAction(action: { type: 'close' } | { type: 'select'; id: string }) {
    if (isDirty) {
      setPendingDiscardAction(action);
      return;
    }
    if (action.type === 'close') onClose();
    else onSelectMemory(action.id);
  }

  function confirmDiscard() {
    const action = pendingDiscardAction;
    setPendingDiscardAction(null);
    if (!action || action.type === 'close') {
      onClose();
    } else {
      onSelectMemory(action.id);
    }
  }

  function handleTabKeyDown(e: KeyboardEvent<HTMLButtonElement>, current: InspectorTab) {
    const idx = INSPECTOR_TABS.indexOf(current);
    let nextIdx: number | null = null;
    if (e.key === 'ArrowRight') nextIdx = (idx + 1) % INSPECTOR_TABS.length;
    else if (e.key === 'ArrowLeft') nextIdx = (idx - 1 + INSPECTOR_TABS.length) % INSPECTOR_TABS.length;
    else if (e.key === 'Home') nextIdx = 0;
    else if (e.key === 'End') nextIdx = INSPECTOR_TABS.length - 1;
    if (nextIdx === null) return;
    e.preventDefault();
    const nextTab = INSPECTOR_TABS[nextIdx];
    setTab(nextTab);
    tabRefs.current[nextTab]?.focus();
  }

  async function reloadContext() {
    if (!memoryId) return;
    setError(null);
    const res = await api.memoryContext(memoryId);
    setCtx(res);
    setEditTitle(res.memory.title);
    setEditSummary(res.memory.summary);
    setEditContent(res.memory.content);
    setEditTags(res.memory.tags.join(', '));
    setEditFiles(res.memory.files.join(', '));
  }

  async function handleSave() {
    if (!mem) return;
    setSaving(true);
    setError(null);
    setSaveNotice(null);
    try {
      await api.updateMemory(mem.id, {
        title: editTitle,
        summary: editSummary,
        content: editContent,
        tags: parseCsvList(editTags),
        files: parseCsvList(editFiles),
      });
      await Promise.all([reloadContext(), onMutated()]);
      setIsEditing(false);
      setSaveNotice('Saved and re-indexed.');
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to save changes');
    } finally {
      setSaving(false);
    }
  }

  async function handleStatus(nextStatus: string, supersededBy?: string) {
    if (!mem) return;
    setSaving(true);
    setError(null);
    try {
      await api.updateMemory(mem.id, {
        status: nextStatus,
        ...(supersededBy !== undefined ? { superseded_by: supersededBy } : {}),
      });
      setSupersedeOpen(false);
      await Promise.all([reloadContext(), onMutated()]);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to update memory status');
    } finally {
      setSaving(false);
    }
  }

  async function handleDismissCorrection(byMemoryId: string) {
    if (!mem) return;
    setSaving(true);
    setError(null);
    try {
      await api.updateMemory(mem.id, { dismiss_correction_by: byMemoryId });
      await Promise.all([reloadContext(), onMutated()]);
      setSaveNotice('Correction removed.');
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to remove the correction');
    } finally {
      setSaving(false);
    }
  }

  async function openSupersedePicker() {
    if (!mem) return;
    setSupersedeOpen(true);
    setSupersedeTarget('');
    setError(null);
    try {
      const res = await api.searchMemories({
        project_id: mem.project_id || undefined,
        limit: 40,
      });
      setSupersedeCandidates(
        res.memories.filter(
          (h) => h.id !== mem.id && h.status !== 'superseded' && h.status !== 'archived',
        ),
      );
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to load replacement candidates');
    }
  }

  async function handleDelete() {
    if (!mem) return;
    setSaving(true);
    setError(null);
    try {
      await api.deleteMemory(mem.id);
      await onMutated();
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to delete memory');
    } finally {
      setSaving(false);
    }
  }

  return (
    <dialog
      ref={dialogRef}
      className="inspector-drawer"
      aria-label="Memory inspector"
      {...({ closedby: isDirty ? 'closerequest' : 'any' } as Record<string, string>)}
    >
      {memoryId ? (
        <>
        <div className="inspector-head">
          <div className="inspector-head-top">
            <div className="tag-row">
              {mem ? (
                <>
                  <span className={`tag ${mem.source_client}`}>{mem.source_client}</span>
                  <span className="tag">{mem.memory_type}</span>
                  <span
                    className={`tag ${
                      mem.status === 'pinned'
                        ? 'accent'
                        : mem.status === 'superseded'
                          ? 'warn'
                          : ''
                    }`}
                  >
                    {mem.status}
                  </span>
                  <span className="tag">{mem.project_name ?? 'global'}</span>
                </>
              ) : (
                <span className="field-hint measure">{memoryId}</span>
              )}
            </div>

            <div className="head-actions">
              {isDirty ? <span className="tag warn">Unsaved</span> : null}
              {mem ? (
                <>
                  <button
                    type="button"
                    className="btn-subtle"
                    disabled={saving}
                    onClick={() => void handleStatus(mem.status === 'pinned' ? 'active' : 'pinned')}
                  >
                    <IconPin size={12} />
                    {mem.status === 'pinned' ? 'Unpin' : 'Pin'}
                  </button>
                  <button
                    type="button"
                    className="btn-subtle"
                    aria-pressed={isEditing}
                    onClick={() => {
                      setTab('details');
                      setIsEditing((prev) => !prev);
                    }}
                  >
                    {isEditing ? 'Reader' : 'Edit'}
                  </button>
                </>
              ) : null}
              <button
                type="button"
                className="icon-btn"
                onClick={() => requestAction({ type: 'close' })}
                aria-label="Close inspector"
                data-tooltip="Close (Esc)"
              >
                <IconClose size={13} />
              </button>
            </div>
          </div>

          {mem ? (
            <div className="kv-grid">
              <span className="kv-pair">
                <span className="kv-k">ID</span>
                <span className="kv-v">{mem.id}</span>
              </span>
              <span className="kv-pair" title={formatUtcTime(mem.updated_at)}>
                <span className="kv-k">Updated</span>
                <span className="kv-v">{formatLocalTime(mem.updated_at)}</span>
              </span>
              <span className="kv-pair">
                <span className="kv-k">Recalls</span>
                <span className={`kv-v ${mem.recall_count > 0 ? 'kv-v--ok' : ''}`}>
                  {mem.recall_count > 0
                    ? `${mem.recall_count}×${
                        mem.last_recalled_clients.length > 0
                          ? ` (${mem.last_recalled_clients.join(', ')})`
                          : ''
                      }`
                    : '0'}
                </span>
              </span>
            </div>
          ) : null}
        </div>

        <div className="inspector-tabs" role="tablist" aria-label="Inspector sections">
          <button
            ref={(el) => {
              tabRefs.current.details = el;
            }}
            id="insp-tab-details"
            type="button"
            role="tab"
            tabIndex={tab === 'details' ? 0 : -1}
            aria-selected={tab === 'details'}
            aria-controls="insp-panel-details"
            className="inspector-tab"
            onClick={() => setTab('details')}
            onKeyDown={(e) => handleTabKeyDown(e, 'details')}
          >
            <IconLink size={13} /> {isEditing ? 'Edit memory' : 'Reader'}
          </button>
          <button
            ref={(el) => {
              tabRefs.current.timeline = el;
            }}
            id="insp-tab-timeline"
            type="button"
            role="tab"
            tabIndex={tab === 'timeline' ? 0 : -1}
            aria-selected={tab === 'timeline'}
            aria-controls="insp-panel-timeline"
            className="inspector-tab"
            onClick={() => setTab('timeline')}
            onKeyDown={(e) => handleTabKeyDown(e, 'timeline')}
          >
            <IconTimeline size={13} /> Timeline &amp; Lineage
            {ctx && ctx.lineage.length > 1 ? ` (${ctx.lineage.length})` : ''}
          </button>
          <button
            ref={(el) => {
              tabRefs.current.connections = el;
            }}
            id="insp-tab-connections"
            type="button"
            role="tab"
            tabIndex={tab === 'connections' ? 0 : -1}
            aria-selected={tab === 'connections'}
            aria-controls="insp-panel-connections"
            className="inspector-tab"
            onClick={() => setTab('connections')}
            onKeyDown={(e) => handleTabKeyDown(e, 'connections')}
          >
            <IconGraph size={13} /> Connections
            {ctx ? ` (${ctx.neighbors.length})` : ''}
          </button>
        </div>

        <div className="inspector-body">
          {pendingDiscardAction ? (
            <div className="callout warn" role="alert">
              <span>You have unsaved edits. Discard them?</span>
              <div className="head-actions">
                <button
                  type="button"
                  className="btn-subtle"
                  onClick={() => setPendingDiscardAction(null)}
                >
                  Keep editing
                </button>
                <button
                  type="button"
                  className="btn-subtle btn-danger"
                  onClick={confirmDiscard}
                >
                  Discard changes
                </button>
              </div>
            </div>
          ) : null}
          {error ? <div className="callout danger" role="alert">{error}</div> : null}
          {saveNotice ? <div className="callout ok" role="status">{saveNotice}</div> : null}

          {loading ? (
            <div className="stack-sm" aria-busy="true">
              <div className="skeleton-bar skeleton-bar--short" />
              <div className="skeleton-bar skeleton-bar--wide" />
              <div className="skeleton-bar skeleton-bar--wide" />
            </div>
          ) : mem ? (
            <>
              {tab === 'details' ? (
                <div
                  id="insp-panel-details"
                  role="tabpanel"
                  aria-labelledby="insp-tab-details"
                  className="stack"
                >
                  {!isEditing ? (
                    <>
                      <h2 className="reader-title">{mem.title}</h2>

                      {mem.corrections?.map((c) => (
                        <div key={c.by_memory_id} className="callout warn">
                          <span>
                            {mem.status === 'pinned' ? 'Still valid?' : 'Possibly outdated:'}{' '}
                            “{c.quote}”. Newer: {c.now}
                          </span>
                          <div className="head-actions">
                            <button
                              type="button"
                              className="btn-subtle"
                              onClick={() => onSelectMemory(c.by_memory_id)}
                            >
                              Open newer memory
                            </button>
                            <button
                              type="button"
                              className="btn-subtle"
                              disabled={saving}
                              onClick={() => void handleDismissCorrection(c.by_memory_id)}
                            >
                              {mem.status === 'pinned' ? 'Still valid' : 'Remove correction'}
                            </button>
                            {mem.status === 'pinned' ? (
                              <button
                                type="button"
                                className="btn-subtle"
                                disabled={saving}
                                onClick={() => void handleStatus('archived')}
                              >
                                No, archive it
                              </button>
                            ) : null}
                          </div>
                        </div>
                      ))}

                      <div className="stack-sm" style={{ gap: '6px' }}>
                        <span className="field-hint">Summary (included in Briefing)</span>
                        <div className="reader-summary">{mem.summary}</div>
                      </div>

                      <div className="stack-sm" style={{ gap: '6px' }}>
                        <div
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: '8px',
                          }}
                        >
                          <span className="field-hint">Full content (loaded on demand)</span>
                          <button
                            type="button"
                            className="btn-subtle"
                            onClick={() => {
                              void navigator.clipboard
                                ?.writeText(mem.content)
                                .then(() => {
                                  setCopiedContent(true);
                                  window.clearTimeout(copyTimerRef.current);
                                  copyTimerRef.current = window.setTimeout(
                                    () => setCopiedContent(false),
                                    1600,
                                  );
                                })
                                .catch(() => {});
                            }}
                          >
                            {copiedContent ? <IconCheck size={12} /> : <IconCopy size={12} />}
                            <span>{copiedContent ? 'Copied' : 'Copy'}</span>
                          </button>
                        </div>
                        <div className="reader-content">{mem.content}</div>
                      </div>

                      {mem.tags.length > 0 ? (
                        <div className="stack-sm" style={{ gap: '4px' }}>
                          <span className="field-hint">Tags (click to filter)</span>
                          <div className="tag-row">
                            {mem.tags.map((t) => (
                              <button
                                key={t}
                                type="button"
                                className="chip"
                                onClick={() => {
                                  onFilterTag?.(t);
                                }}
                              >
                                <IconTag size={11} />
                                <span className="chip-label">{t}</span>
                              </button>
                            ))}
                          </div>
                        </div>
                      ) : null}

                      {mem.files.length > 0 ? (
                        <div className="stack-sm" style={{ gap: '4px' }}>
                          <span className="field-hint">Files (click to filter)</span>
                          <div className="tag-row">
                            {mem.files.map((f) => (
                              <button
                                key={f}
                                type="button"
                                className="chip chip--file"
                                onClick={() => {
                                  onFilterFile?.(f);
                                }}
                              >
                                <IconFile size={11} />
                                <span className="chip-label">{f}</span>
                              </button>
                            ))}
                          </div>
                        </div>
                      ) : null}
                    </>
                  ) : (
                    <>
                      <div className="field">
                        <label htmlFor="insp-title">Title</label>
                        <input
                          id="insp-title"
                          className="input"
                          value={editTitle}
                          onChange={(e) => setEditTitle(e.target.value)}
                        />
                      </div>

                      <div className="field">
                        <label htmlFor="insp-summary">Summary (included in Briefing)</label>
                        <textarea
                          id="insp-summary"
                          className="textarea"
                          rows={3}
                          style={{ minHeight: '72px' }}
                          value={editSummary}
                          onChange={(e) => setEditSummary(e.target.value)}
                        />
                      </div>

                      <div className="field">
                        <label htmlFor="insp-content">Full content (loaded on demand)</label>
                        <textarea
                          id="insp-content"
                          className="textarea"
                          rows={7}
                          value={editContent}
                          onChange={(e) => setEditContent(e.target.value)}
                        />
                      </div>

                      <div className="grid-2">
                        <div className="field">
                          <label htmlFor="insp-tags">Edit tags (comma-separated)</label>
                          <input
                            id="insp-tags"
                            className="input input--mono"
                            value={editTags}
                            onChange={(e) => setEditTags(e.target.value)}
                          />
                        </div>
                        <div className="field">
                          <label htmlFor="insp-files">Edit files (comma-separated)</label>
                          <input
                            id="insp-files"
                            className="input input--mono"
                            value={editFiles}
                            onChange={(e) => setEditFiles(e.target.value)}
                          />
                        </div>
                      </div>
                    </>
                  )}
                </div>
              ) : null}

              {tab === 'timeline' ? (
                <div
                  id="insp-panel-timeline"
                  role="tabpanel"
                  aria-labelledby="insp-tab-timeline"
                  className="stack"
                >
                  <section className="stack-sm">
                    <h3 className="panel-title">Supersession lineage</h3>
                    {ctx && ctx.lineage.length > 1 ? (
                      <div className="lineage-chain">
                        {ctx.lineage.map((item, idx) => (
                          <button
                            key={item.id}
                            type="button"
                            className={`lineage-step${item.id === mem.id ? ' lineage-step--current' : ''}`}
                            onClick={() => requestAction({ type: 'select', id: item.id })}
                          >
                            <div style={{ minWidth: 0 }}>
                              <div className="tag-row">
                                <span className="field-hint measure">v{idx + 1}</span>
                                <span className={`tag ${item.source_client}`}>
                                  {item.source_client}
                                </span>
                                <span
                                  className={`tag ${
                                    item.status === 'pinned'
                                      ? 'accent'
                                      : item.status === 'superseded'
                                        ? 'warn'
                                        : 'ok'
                                  }`}
                                >
                                  {item.status}
                                </span>
                              </div>
                              <div
                                style={{
                                  marginTop: '4px',
                                  fontSize: 'var(--text-sm)',
                                  fontWeight: 500,
                                }}
                              >
                                {item.title}
                              </div>
                            </div>
                            <span className="field-hint measure" title={formatUtcTime(item.updated_at)}>
                              {formatLocalTime(item.updated_at)}
                            </span>
                          </button>
                        ))}
                      </div>
                    ) : (
                      <p className="field-hint">
                        No prior or superseding versions linked to this memory.
                      </p>
                    )}
                  </section>

                  <section className="stack-sm">
                    <h3 className="panel-title">Chronological project timeline</h3>
                    {ctx && ctx.timeline.length > 0 ? (
                      <div className="lineage-chain">
                        {ctx.timeline.map((item) => (
                          <button
                            key={item.id}
                            type="button"
                            className={`lineage-step${item.id === mem.id ? ' lineage-step--current' : ''}`}
                            onClick={() => requestAction({ type: 'select', id: item.id })}
                          >
                            <div style={{ minWidth: 0 }}>
                              <div className="tag-row">
                                <span className={`tag ${item.source_client}`}>
                                  {item.source_client}
                                </span>
                                <span className="field-hint">{item.memory_type}</span>
                              </div>
                              <div style={{ marginTop: '4px', fontSize: 'var(--text-sm)' }}>
                                {item.title}
                              </div>
                            </div>
                            <span className="field-hint measure" title={formatUtcTime(item.updated_at)}>
                              {formatLocalTime(item.updated_at)}
                            </span>
                          </button>
                        ))}
                      </div>
                    ) : (
                      <p className="field-hint">No neighboring memories in timeline.</p>
                    )}
                  </section>
                </div>
              ) : null}

              {tab === 'connections' ? (
                <div
                  id="insp-panel-connections"
                  role="tabpanel"
                  aria-labelledby="insp-tab-connections"
                  className="stack"
                >
                  {ctx && ctx.neighbors.length > 0 ? (
                    <>
                      <LocalNeighborSvg
                        centerTitle={mem.title}
                        neighbors={ctx.neighbors}
                        onSelectMemory={(id) => requestAction({ type: 'select', id })}
                      />

                      <div className="lineage-chain">
                        {ctx.neighbors.map((link) => (
                          <button
                            key={`${link.memory.id}-${link.edge_kind}-${link.direction}-${link.label}`}
                            type="button"
                            className="lineage-step"
                            onClick={() => requestAction({ type: 'select', id: link.memory.id })}
                          >
                            <div style={{ minWidth: 0 }}>
                              <div className="tag-row">
                                <span
                                  className="tag"
                                  style={{
                                    borderColor: EDGE_COLORS[link.edge_kind],
                                    color: EDGE_COLORS[link.edge_kind],
                                  }}
                                >
                                  {EDGE_KIND_LABELS[link.edge_kind] ?? link.edge_kind}
                                </span>
                                <span className="field-hint measure">{link.label}</span>
                                <span className={`tag ${link.memory.source_client}`}>
                                  {link.memory.source_client}
                                </span>
                              </div>
                              <div style={{ marginTop: '4px', fontSize: 'var(--text-sm)' }}>
                                {link.memory.title}
                              </div>
                            </div>
                            <span className="field-hint">Inspect</span>
                          </button>
                        ))}
                      </div>
                    </>
                  ) : (
                    <div className="empty-state" style={{ paddingInline: 0 }}>
                      <p>
                        No derived connections yet (shared files, same session, supersession, or
                        vector similarity above 72%).
                      </p>
                    </div>
                  )}
                </div>
              ) : null}
            </>
          ) : null}
        </div>

        {mem && supersedeOpen ? (
          <div
            style={{
              padding: 'var(--space-sm) var(--space-md)',
              borderTop: 'var(--rule-hair) solid var(--color-rule)',
              background: 'var(--color-paper-3)',
              display: 'flex',
              flexDirection: 'column',
              gap: 'var(--space-xs)',
            }}
          >
            <span className="field-hint">
              Link replacement memory (optional — builds supersession lineage &amp; graph arrow)
            </span>
            <RimSelect
              ariaLabel="Superseded by memory"
              fullWidth
              value={supersedeTarget}
              options={[
                { value: '', label: 'Status only (no replacement link)' },
                ...supersedeCandidates.map((c) => ({
                  value: c.id,
                  label: c.title,
                  meta: c.memory_type,
                })),
              ]}
              onChange={setSupersedeTarget}
            />
            <div className="head-actions" style={{ justifyContent: 'flex-end' }}>
              <button
                type="button"
                className="btn"
                disabled={saving}
                onClick={() => setSupersedeOpen(false)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn btn-primary"
                disabled={saving}
                aria-busy={saving}
                onClick={() => void handleStatus('superseded', supersedeTarget)}
              >
                {saving ? 'Updating...' : 'Confirm supersede'}
              </button>
            </div>
          </div>
        ) : null}

        {mem ? (
          <div className="inspector-foot">
            <div className="head-actions">
              {tab === 'details' && isEditing ? (
                <button
                  type="button"
                  className="btn btn-primary"
                  disabled={!isDirty || saving}
                  aria-busy={saving}
                  onClick={() => void handleSave()}
                >
                  {saving ? 'Saving...' : 'Save changes'}
                </button>
              ) : tab === 'details' ? (
                <button
                  type="button"
                  className="btn"
                  disabled={saving}
                  onClick={() => setIsEditing(true)}
                >
                  Edit fields
                </button>
              ) : null}
              <button
                type="button"
                className="btn"
                disabled={saving}
                onClick={() => {
                  if (mem.status === 'superseded') {
                    void handleStatus('active', '');
                  } else {
                    void openSupersedePicker();
                  }
                }}
              >
                {mem.status === 'superseded' ? 'Restore active' : 'Mark superseded'}
              </button>
              <button
                type="button"
                className="btn"
                disabled={saving}
                onClick={() =>
                  void handleStatus(mem.status === 'archived' ? 'active' : 'archived')
                }
              >
                {mem.status === 'archived' ? 'Unarchive' : 'Archive'}
              </button>
            </div>

            {confirmDelete ? (
              <div className="head-actions">
                <button type="button" className="btn" onClick={() => setConfirmDelete(false)}>
                  Cancel
                </button>
                <button
                  type="button"
                  className="btn btn-danger"
                  disabled={saving}
                  onClick={() => void handleDelete()}
                >
                  Confirm delete
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="btn btn-danger"
                disabled={saving}
                onClick={() => setConfirmDelete(true)}
              >
                Delete
              </button>
            )}
          </div>
        ) : null}
        </>
      ) : null}
    </dialog>
  );
}

import { useId, useState } from 'react';
import { api, formatLocalTime, formatUtcTime } from '../api';
import {
  type PromoteMemoryDraft,
  type ReviewSectionFilter,
  draftFromFeedbackItem,
  draftFromPromptPattern,
  hasAnyReviewItems,
  validatePromoteDraft,
} from '../controllers/reviewModel';
import type {
  Project,
  ReviewCorrectionItem,
  ReviewDuplicateItem,
  ReviewFeedbackItem,
  ReviewPromptPattern,
  ReviewReport,
} from '../types';
import { IconCheck } from './Icons';
import { ModalDialog } from './ModalDialog';
import { RimSelect } from './RimSelect';

interface MemoryReviewPanelProps {
  report: ReviewReport | null;
  loading: boolean;
  error: string | null;
  projects: Project[];
  projectId: string;
  onProjectChange: (projectId: string) => void;
  onSelectMemory: (memoryId: string) => void;
  onRefresh: () => void;
  onMutated: () => Promise<void>;
}

interface ReviewNotice {
  kind: 'ok' | 'danger';
  text: string;
  undoFingerprint?: string;
}

const MEMORY_TYPE_OPTIONS = [
  { value: 'preference', label: 'preference' },
  { value: 'decision', label: 'decision' },
  { value: 'pattern', label: 'pattern' },
  { value: 'architecture', label: 'architecture' },
  { value: 'bugfix', label: 'bugfix' },
];

export function MemoryReviewPanel({
  report,
  loading,
  error,
  projects,
  projectId,
  onProjectChange,
  onSelectMemory,
  onRefresh,
  onMutated,
}: MemoryReviewPanelProps) {
  const [section, setSection] = useState<ReviewSectionFilter>('all');
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [notice, setNotice] = useState<ReviewNotice | null>(null);
  const [draft, setDraft] = useState<PromoteMemoryDraft | null>(null);
  const [draftError, setDraftError] = useState<string | null>(null);
  const [savingDraft, setSavingDraft] = useState(false);

  const titleInputId = useId();
  const summaryInputId = useId();
  const contentInputId = useId();

  const projectOptions = [
    { value: '', label: 'All projects' },
    ...projects.map((p) => ({ value: p.id, label: p.name, meta: p.privacy_mode })),
  ];
  const modalProjectOptions = projects.map((p) => ({
    value: p.id,
    label: p.name,
    meta: p.privacy_mode,
  }));

  async function runAction(key: string, fn: () => Promise<ReviewNotice>) {
    setBusyKey(key);
    setNotice(null);
    try {
      const next = await fn();
      await onMutated();
      setNotice(next);
    } catch (e) {
      setNotice({
        kind: 'danger',
        text: e instanceof Error ? e.message : 'Action failed',
      });
    } finally {
      setBusyKey(null);
    }
  }

  function handleKeepValid(item: ReviewCorrectionItem) {
    const key = `valid:${item.memory.id}:${item.other.id}`;
    void runAction(key, async () => {
      await api.updateMemory(item.memory.id, { dismiss_correction_by: item.other.id });
      return {
        kind: 'ok',
        text: `Marked "${item.memory.title}" as still valid.`,
      };
    });
  }

  function handleArchiveMemory(memoryId: string, title: string, keyPrefix: string) {
    void runAction(`${keyPrefix}:${memoryId}`, async () => {
      await api.updateMemory(memoryId, { status: 'archived' });
      return {
        kind: 'ok',
        text: `Archived "${title}".`,
      };
    });
  }

  function handleDismissPrompt(fingerprint: string, targetProjectId: string, label: string) {
    void runAction(`dismiss:${fingerprint}`, async () => {
      await api.dismissReviewItem(fingerprint, targetProjectId);
      return {
        kind: 'ok',
        text: `Dismissed "${label}".`,
        undoFingerprint: fingerprint,
      };
    });
  }

  function handleUndoDismiss(fingerprint: string) {
    void runAction(`undo:${fingerprint}`, async () => {
      await api.restoreReviewItem(fingerprint);
      return {
        kind: 'ok',
        text: 'Restored dismissed prompt suggestion.',
      };
    });
  }

  function handleRestoreAllDismissed() {
    void runAction('clear-dismissals', async () => {
      const res = await api.clearReviewDismissals(projectId || undefined);
      return {
        kind: 'ok',
        text: `Restored ${res.cleared} dismissed prompt suggestion${res.cleared === 1 ? '' : 's'}.`,
      };
    });
  }

  async function handleSaveDraft() {
    if (!draft) return;
    const err = validatePromoteDraft(draft);
    if (err) {
      setDraftError(err);
      return;
    }
    setSavingDraft(true);
    setDraftError(null);
    try {
      await api.createMemory({
        scope: 'project',
        project_id: draft.project_id,
        memory_type: draft.memory_type,
        title: draft.title.trim(),
        summary: draft.summary.trim(),
        content: draft.content.trim(),
      });
      await api.dismissReviewItem(draft.fingerprint, draft.project_id);
      const savedTitle = draft.title.trim();
      setDraft(null);
      await onMutated();
      setNotice({
        kind: 'ok',
        text: `Saved "${savedTitle}" to project memory.`,
      });
    } catch (e) {
      setDraftError(e instanceof Error ? e.message : 'Failed to save memory');
    } finally {
      setSavingDraft(false);
    }
  }

  const counts = report?.counts;
  const showCorrections =
    (section === 'all' || section === 'corrections') && (report?.corrections.length ?? 0) > 0;
  const showDuplicates =
    (section === 'all' || section === 'duplicates') && (report?.duplicates.length ?? 0) > 0;
  const showPrompts =
    (section === 'all' || section === 'prompts') && (report?.recurring_prompts.length ?? 0) > 0;
  const showFeedback =
    (section === 'all' || section === 'feedback') && (report?.feedback.length ?? 0) > 0;
  const anyVisible = showCorrections || showDuplicates || showPrompts || showFeedback;

  return (
    <div className="review-panel">
      <div className="toolbar review-toolbar">
        <RimSelect
          ariaLabel="Filter review by project"
          value={projectId}
          options={projectOptions}
          onChange={onProjectChange}
        />

        <fieldset className="seg-group seg-group--tail" aria-label="Review sections">
          <button
            type="button"
            className="seg-btn"
            aria-pressed={section === 'all'}
            onClick={() => setSection('all')}
          >
            All{counts ? ` (${counts.total_all + counts.feedback})` : ''}
          </button>
          <button
            type="button"
            className="seg-btn"
            aria-pressed={section === 'corrections'}
            onClick={() => setSection('corrections')}
          >
            Corrections{counts ? ` (${counts.corrections})` : ''}
          </button>
          <button
            type="button"
            className="seg-btn"
            aria-pressed={section === 'duplicates'}
            onClick={() => setSection('duplicates')}
          >
            Duplicates{counts ? ` (${counts.duplicates})` : ''}
          </button>
          <button
            type="button"
            className="seg-btn"
            aria-pressed={section === 'prompts'}
            onClick={() => setSection('prompts')}
          >
            Recurring{counts ? ` (${counts.recurring_prompts})` : ''}
          </button>
          <button
            type="button"
            className="seg-btn"
            aria-pressed={section === 'feedback'}
            onClick={() => setSection('feedback')}
          >
            One-off cues{counts ? ` (${counts.feedback})` : ''}
          </button>
        </fieldset>

        <button
          type="button"
          className="btn review-refresh-btn"
          disabled={loading}
          onClick={onRefresh}
        >
          {loading ? 'Checking…' : 'Refresh'}
        </button>
      </div>

      {notice ? (
        <div
          className={`callout ${notice.kind === 'danger' ? 'callout--danger' : 'callout--ok'} review-notice`}
          role={notice.kind === 'danger' ? 'alert' : 'status'}
        >
          <span>{notice.text}</span>
          {notice.undoFingerprint ? (
            <button
              type="button"
              className="btn-subtle"
              disabled={busyKey !== null}
              onClick={() => handleUndoDismiss(notice.undoFingerprint as string)}
            >
              Undo
            </button>
          ) : null}
        </div>
      ) : null}

      {error ? (
        <section className="panel">
          <div className="panel-body">
            <div className="callout callout--danger" role="alert">
              <span>{error}</span>
              <button type="button" className="btn-subtle" onClick={onRefresh}>
                Retry
              </button>
            </div>
          </div>
        </section>
      ) : !report && loading ? (
        <section className="panel" aria-busy="true" aria-label="Loading memory review">
          <div className="panel-body">
            <div className="skeleton-row">
              <div className="skeleton-bar skeleton-bar--short" />
              <div className="skeleton-bar skeleton-bar--wide" />
            </div>
            <div className="skeleton-row">
              <div className="skeleton-bar skeleton-bar--med" />
              <div className="skeleton-bar skeleton-bar--wide" />
            </div>
          </div>
        </section>
      ) : !hasAnyReviewItems(report) ? (
        <section className="panel">
          <div className="panel-body review-empty">
            <div className="review-empty-icon">
              <IconCheck size={18} />
            </div>
            <h2 className="review-empty-title">Nothing needs review</h2>
            <p className="field-hint">
              No unresolved corrections, duplicate notes, or uncaptured recurring prompts in this
              scope.
            </p>
            {report ? (
              <p className="field-hint measure">
                Scanned {report.scanned_memories} active memories and {report.scanned_prompts}{' '}
                recent prompts locally.
              </p>
            ) : null}
            {report && report.counts.dismissed_count > 0 ? (
              <button
                type="button"
                className="btn-subtle"
                disabled={busyKey !== null}
                onClick={handleRestoreAllDismissed}
              >
                Restore {report.counts.dismissed_count} dismissed suggestion
                {report.counts.dismissed_count === 1 ? '' : 's'}
              </button>
            ) : null}
          </div>
        </section>
      ) : !anyVisible ? (
        <section className="panel">
          <div className="panel-body review-empty">
            <h2 className="review-empty-title">No items in this section</h2>
            <p className="field-hint">Switch back to All to inspect other review findings.</p>
            <button type="button" className="btn-subtle" onClick={() => setSection('all')}>
              Show all
            </button>
          </div>
        </section>
      ) : (
        <div className="review-sections">
          {showCorrections && report ? (
            <section className="panel review-section">
              <header className="panel-head">
                <div>
                  <h2 className="panel-title">Flagged corrections</h2>
                  <p className="field-hint">
                    Memories contradicted by a newer note — pinned rules always wait for your call.
                  </p>
                </div>
                <span className="tag warn measure">{report.counts.corrections}</span>
              </header>
              <div className="review-list">
                {report.corrections.map((item) => (
                  <CorrectionCard
                    key={`${item.memory.id}:${item.other.id}`}
                    item={item}
                    busy={busyKey !== null}
                    onInspect={onSelectMemory}
                    onKeepValid={() => handleKeepValid(item)}
                    onArchiveOld={() =>
                      handleArchiveMemory(item.memory.id, item.memory.title, 'archive-corr')
                    }
                  />
                ))}
              </div>
            </section>
          ) : null}

          {showDuplicates && report ? (
            <section className="panel review-section">
              <header className="panel-head">
                <div>
                  <h2 className="panel-title">Possible duplicates</h2>
                  <p className="field-hint">
                    Same-project notes sharing identical text or the same title.
                  </p>
                </div>
                <span className="tag measure">{report.counts.duplicates}</span>
              </header>
              <div className="review-list">
                {report.duplicates.map((item) => (
                  <DuplicateCard
                    key={`${item.memory.id}:${item.other.id}`}
                    item={item}
                    busy={busyKey !== null}
                    onInspect={onSelectMemory}
                    onArchiveOther={() =>
                      handleArchiveMemory(item.other.id, item.other.title, 'archive-dup')
                    }
                  />
                ))}
              </div>
            </section>
          ) : null}

          {showPrompts && report ? (
            <section className="panel review-section">
              <header className="panel-head">
                <div>
                  <h2 className="panel-title">Recurring prompts</h2>
                  <p className="field-hint">
                    Repeated across 2+ sessions in the same project and not yet matched verbatim in
                    active memory. Local keyword match (zero LLM cost).
                  </p>
                </div>
                <span className="tag accent measure">{report.counts.recurring_prompts}</span>
              </header>
              <div className="review-list">
                {report.recurring_prompts.map((pattern) => (
                  <PromptPatternCard
                    key={pattern.fingerprint}
                    pattern={pattern}
                    busy={busyKey !== null}
                    onInspect={onSelectMemory}
                    onPromote={() => {
                      setDraftError(null);
                      setDraft(draftFromPromptPattern(pattern));
                    }}
                    onDismiss={() =>
                      handleDismissPrompt(
                        pattern.fingerprint,
                        pattern.project_id,
                        pattern.suggested_title,
                      )
                    }
                  />
                ))}
              </div>
            </section>
          ) : null}

          {showFeedback && report ? (
            <section className="panel review-section">
              <header className="panel-head">
                <div>
                  <h2 className="panel-title">One-off preference cues</h2>
                  <p className="field-hint">
                    Single-session prompts with rule words (&ldquo;always&rdquo;, &ldquo;never&rdquo;,
                    &ldquo;jangan&rdquo;, &ldquo;selalu&rdquo;). Verify before saving as durable
                    memory.
                  </p>
                </div>
                <span className="tag measure">{report.counts.feedback}</span>
              </header>
              <div className="review-list">
                {report.feedback.map((item) => (
                  <FeedbackCard
                    key={item.fingerprint}
                    item={item}
                    busy={busyKey !== null}
                    onPromote={() => {
                      setDraftError(null);
                      setDraft(draftFromFeedbackItem(item));
                    }}
                    onDismiss={() =>
                      handleDismissPrompt(item.fingerprint, item.project_id, item.suggested_title)
                    }
                  />
                ))}
              </div>
            </section>
          ) : null}

          {report ? (
            <footer className="review-foot">
              <span className="field-hint measure">
                Scanned {report.scanned_memories} active memories &amp; {report.scanned_prompts}{' '}
                recent prompts{report.more_prompts ? ' (latest 500)' : ''} · 100% local SQLite
              </span>
              {report.counts.dismissed_count > 0 ? (
                <button
                  type="button"
                  className="btn-subtle"
                  disabled={busyKey !== null}
                  onClick={handleRestoreAllDismissed}
                >
                  Restore {report.counts.dismissed_count} dismissed
                </button>
              ) : null}
            </footer>
          ) : null}
        </div>
      )}

      <ModalDialog
        open={draft !== null}
        title="Save recurring prompt as memory"
        preventClose={savingDraft}
        onClose={() => {
          if (!savingDraft) setDraft(null);
        }}
        footer={
          <div className="review-modal-footer">
            <button
              type="button"
              className="btn"
              disabled={savingDraft}
              onClick={() => setDraft(null)}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-primary"
              disabled={savingDraft}
              onClick={() => void handleSaveDraft()}
            >
              {savingDraft ? 'Saving…' : 'Save memory'}
            </button>
          </div>
        }
      >
        {draft ? (
          <div className="review-modal-form">
            {draftError ? (
              <div className="callout callout--danger" role="alert">
                {draftError}
              </div>
            ) : null}

            <div className="review-modal-row">
              <div className="field">
                <span className="field-label">Project</span>
                <RimSelect
                  ariaLabel="Target project"
                  value={draft.project_id}
                  options={modalProjectOptions}
                  onChange={(pid) => setDraft((prev) => (prev ? { ...prev, project_id: pid } : prev))}
                />
              </div>
              <div className="field">
                <span className="field-label">Type</span>
                <RimSelect
                  ariaLabel="Memory type"
                  value={draft.memory_type}
                  options={MEMORY_TYPE_OPTIONS}
                  onChange={(t) => setDraft((prev) => (prev ? { ...prev, memory_type: t } : prev))}
                />
              </div>
            </div>

            <div className="field">
              <label className="field-label" htmlFor={titleInputId}>
                Title
              </label>
              <input
                id={titleInputId}
                type="text"
                className="input"
                value={draft.title}
                onChange={(e) =>
                  setDraft((prev) => (prev ? { ...prev, title: e.target.value } : prev))
                }
              />
            </div>

            <div className="field">
              <label className="field-label" htmlFor={summaryInputId}>
                Summary
              </label>
              <input
                id={summaryInputId}
                type="text"
                className="input"
                value={draft.summary}
                onChange={(e) =>
                  setDraft((prev) => (prev ? { ...prev, summary: e.target.value } : prev))
                }
              />
            </div>

            <div className="field">
              <label className="field-label" htmlFor={contentInputId}>
                Details
              </label>
              <textarea
                id={contentInputId}
                className="input review-textarea"
                rows={5}
                value={draft.content}
                onChange={(e) =>
                  setDraft((prev) => (prev ? { ...prev, content: e.target.value } : prev))
                }
              />
            </div>
          </div>
        ) : null}
      </ModalDialog>
    </div>
  );
}

function CorrectionCard({
  item,
  busy,
  onInspect,
  onKeepValid,
  onArchiveOld,
}: {
  item: ReviewCorrectionItem;
  busy: boolean;
  onInspect: (id: string) => void;
  onKeepValid: () => void;
  onArchiveOld: () => void;
}) {
  const isPinned = item.memory.status === 'pinned';
  return (
    <article className="review-card">
      <div className="review-card-meta">
        <div className="tag-row">
          <span className="tag warn">{isPinned ? 'still valid?' : 'possibly outdated'}</span>
          {isPinned ? <span className="tag accent">pinned</span> : null}
          <span className="meta-item">{item.memory.project_name ?? 'global'}</span>
          <span className={`tag ${item.memory.source_client}`}>{item.memory.source_client}</span>
        </div>
        <time
          className="field-hint measure"
          dateTime={item.corrected_at}
          title={formatUtcTime(item.corrected_at)}
        >
          Flagged {formatLocalTime(item.corrected_at)}
        </time>
      </div>

      <div className="review-pair-grid">
        <div className="review-col">
          <span className="review-col-kicker">Existing note</span>
          <h3 className="review-card-title">
            <button
              type="button"
              className="review-title-link"
              onClick={() => onInspect(item.memory.id)}
            >
              {item.memory.title}
            </button>
          </h3>
          <p className="review-card-summary">{item.memory.summary}</p>
          <p className="review-quote">
            <span className="review-quote-label">Flagged phrase:</span> &ldquo;{item.quote}&rdquo;
          </p>
        </div>

        <div className="review-col">
          <span className="review-col-kicker">Newer source</span>
          <h3 className="review-card-title">
            <button
              type="button"
              className="review-title-link"
              onClick={() => onInspect(item.other.id)}
            >
              {item.other.title}
            </button>
          </h3>
          <p className="review-card-summary">{item.other.summary}</p>
          <p className="review-now">
            <span className="review-quote-label">Now:</span> {item.now}
          </p>
        </div>
      </div>

      <div className="review-card-actions">
        <button type="button" className="btn" disabled={busy} onClick={onKeepValid}>
          <IconCheck size={13} /> {isPinned ? 'Still valid' : 'Remove warning'}
        </button>
        <button type="button" className="btn btn-danger" disabled={busy} onClick={onArchiveOld}>
          Archive old
        </button>
        <button
          type="button"
          className="btn-subtle"
          onClick={() => onInspect(item.memory.id)}
        >
          Inspect
        </button>
      </div>
    </article>
  );
}

function DuplicateCard({
  item,
  busy,
  onInspect,
  onArchiveOther,
}: {
  item: ReviewDuplicateItem;
  busy: boolean;
  onInspect: (id: string) => void;
  onArchiveOther: () => void;
}) {
  const isIdentical = item.reason === 'matching_text';
  return (
    <article className="review-card">
      <div className="review-card-meta">
        <div className="tag-row">
          <span className={`tag ${isIdentical ? 'warn' : ''}`}>
            {isIdentical ? 'identical text' : 'same title'}
          </span>
          <span className="meta-item">{item.project_name ?? 'global'}</span>
        </div>
        {!isIdentical ? (
          <span className="field-hint">Inspect both — same title can hold distinct details</span>
        ) : null}
      </div>

      <div className="review-pair-grid">
        <div className="review-col">
          <span className="review-col-kicker">
            Kept anchor · {item.memory.status === 'pinned' ? 'pinned' : 'newer'}
          </span>
          <h3 className="review-card-title">
            <button
              type="button"
              className="review-title-link"
              onClick={() => onInspect(item.memory.id)}
            >
              {item.memory.title}
            </button>
          </h3>
          <p className="review-card-summary">{item.memory.summary}</p>
          <span className="field-hint measure">
            {item.memory.recall_count}x recalled · {formatLocalTime(item.memory.updated_at)}
          </span>
        </div>

        <div className="review-col">
          <span className="review-col-kicker">Duplicate candidate</span>
          <h3 className="review-card-title">
            <button
              type="button"
              className="review-title-link"
              onClick={() => onInspect(item.other.id)}
            >
              {item.other.title}
            </button>
          </h3>
          <p className="review-card-summary">{item.other.summary}</p>
          <span className="field-hint measure">
            {item.other.recall_count}x recalled · {formatLocalTime(item.other.updated_at)}
          </span>
        </div>
      </div>

      <div className="review-card-actions">
        <button type="button" className="btn btn-danger" disabled={busy} onClick={onArchiveOther}>
          Archive duplicate
        </button>
        <button
          type="button"
          className="btn-subtle"
          onClick={() => onInspect(item.memory.id)}
        >
          Inspect kept
        </button>
        <button
          type="button"
          className="btn-subtle"
          onClick={() => onInspect(item.other.id)}
        >
          Inspect candidate
        </button>
      </div>
    </article>
  );
}

function PromptPatternCard({
  pattern,
  busy,
  onInspect,
  onPromote,
  onDismiss,
}: {
  pattern: ReviewPromptPattern;
  busy: boolean;
  onInspect: (id: string) => void;
  onPromote: () => void;
  onDismiss: () => void;
}) {
  return (
    <article className="review-card">
      <div className="review-card-meta">
        <div className="tag-row">
          <span className="tag accent measure">{pattern.session_count} sessions</span>
          <span className="meta-item">{pattern.project_name ?? pattern.project_id}</span>
        </div>
      </div>

      <h3 className="review-card-title">{pattern.suggested_title}</h3>

      <ul className="review-examples">
        {pattern.examples.map((ex) => (
          <li key={ex.event_id} className="review-example-item">
            <span className={`tag ${ex.client}`}>{ex.client}</span>
            <span className="review-example-text">{ex.excerpt}</span>
            <time
              className="field-hint measure"
              dateTime={ex.at}
              title={formatUtcTime(ex.at)}
            >
              {formatLocalTime(ex.at)}
            </time>
          </li>
        ))}
      </ul>

      {pattern.related.length > 0 ? (
        <div className="review-related">
          <span className="field-hint">Related memory:</span>
          {pattern.related.map((rel) => (
            <button
              key={rel.id}
              type="button"
              className="chip"
              onClick={() => onInspect(rel.id)}
            >
              <span className="chip-label">{rel.title}</span>
            </button>
          ))}
        </div>
      ) : null}

      <div className="review-card-actions">
        <button type="button" className="btn btn-primary" disabled={busy} onClick={onPromote}>
          Save as memory
        </button>
        <button type="button" className="btn-subtle" disabled={busy} onClick={onDismiss}>
          Dismiss
        </button>
      </div>
    </article>
  );
}

function FeedbackCard({
  item,
  busy,
  onPromote,
  onDismiss,
}: {
  item: ReviewFeedbackItem;
  busy: boolean;
  onPromote: () => void;
  onDismiss: () => void;
}) {
  return (
    <article className="review-card">
      <div className="review-card-meta">
        <div className="tag-row">
          <span className={`tag ${item.client}`}>{item.client}</span>
          <span className="meta-item">{item.project_name ?? item.project_id}</span>
        </div>
        <time className="field-hint measure" dateTime={item.at} title={formatUtcTime(item.at)}>
          {formatLocalTime(item.at)}
        </time>
      </div>

      <p className="review-card-summary">{item.excerpt}</p>

      <div className="review-card-actions">
        <button type="button" className="btn" disabled={busy} onClick={onPromote}>
          Save as memory
        </button>
        <button type="button" className="btn-subtle" disabled={busy} onClick={onDismiss}>
          Dismiss
        </button>
      </div>
    </article>
  );
}

import {
  cacheHitPercent,
  formatClientHealthMeta,
  formatCompactTokens,
  formatRecallFootprint,
  sessionAnomalyBadges,
  sessionCacheHitPercent,
} from '../controllers/clientUsageModel';
import type { ClientUsageStat, SessionSummary } from '../types';

export function ClientHealthStrip({
  stats,
  loading,
  error,
  activeClient,
  onSelectClient,
  onRetry,
}: {
  stats: ClientUsageStat[];
  loading: boolean;
  error?: string | null;
  activeClient: string;
  onSelectClient: (client: string) => void;
  onRetry?: () => void;
}) {
  return (
    <section
      className="panel"
      style={{ marginBottom: 'var(--space-md)' }}
      aria-label="Client session cache health and recall footprint"
    >
      <div className="panel-header">
        <h2 className="panel-title">Client session usage &amp; recall footprint</h2>
        <span className="field-hint">Local-only · passive hook telemetry</span>
      </div>
      {error ? (
        <div className="callout danger" style={{ margin: 'var(--space-sm)' }} role="alert">
          <span>{error}</span>
          {onRetry ? (
            <button type="button" className="btn btn-danger" onClick={onRetry}>
              Retry
            </button>
          ) : null}
        </div>
      ) : loading && stats.length === 0 ? (
        <div className="skeleton-row">
          <div className="skeleton-bar skeleton-bar--wide" />
        </div>
      ) : stats.length === 0 ? (
        <div style={{ padding: 'var(--space-xs) var(--space-sm)' }}>
          <span className="field-hint">
            No client session usage recorded yet — token &amp; cache health appear automatically on
            Turn End.
          </span>
        </div>
      ) : (
        <div
          style={{
            display: 'grid',
            gridTemplateColumns: 'repeat(auto-fit, minmax(220px, 1fr))',
            gap: 'var(--space-xs)',
            padding: 'var(--space-sm)',
          }}
        >
          {stats.map((st) => {
            const hit = cacheHitPercent(
              st.input_tokens,
              st.cache_read_tokens,
              st.cache_creation_tokens,
            );
            const selected = activeClient === st.client;
            const meta = formatClientHealthMeta(st);
            return (
              <button
                key={st.client}
                type="button"
                className="btn-subtle"
                aria-pressed={selected}
                onClick={() => onSelectClient(selected ? '' : st.client)}
                style={{
                  display: 'flex',
                  flexDirection: 'column',
                  alignItems: 'flex-start',
                  gap: 4,
                  padding: 'var(--space-xs) var(--space-sm)',
                  textAlign: 'left',
                  border: selected
                    ? '1px solid var(--accent)'
                    : '1px solid var(--border-subtle)',
                  borderRadius: 'var(--radius-sm)',
                }}
              >
                <div
                  className="tag-row"
                  style={{ width: '100%', justifyContent: 'space-between', flexWrap: 'wrap' }}
                >
                  <span className={`tag ${st.client}`}>{st.client}</span>
                  <div className="tag-row">
                    {hit !== null ? (
                      <span
                        className={`tag measure ${hit >= 80 ? 'ok' : hit < 50 ? 'danger' : 'warn'}`}
                      >
                        {hit}% cache
                      </span>
                    ) : null}
                    {st.heavy_call1_sessions > 0 ? (
                      <span className="tag warn">Heavy Call-1 ({st.heavy_call1_sessions})</span>
                    ) : null}
                    {st.cache_drop_count > 0 ? (
                      <span className="tag danger">Drop ×{st.cache_drop_count}</span>
                    ) : null}
                    {st.model_switch_count > 0 ? (
                      <span className="tag warn">Switch ×{st.model_switch_count}</span>
                    ) : null}
                  </div>
                </div>
                <span className="field-hint measure" style={{ lineHeight: 1.4 }}>
                  {st.sessions} {st.sessions === 1 ? 'session' : 'sessions'}
                  {st.turns > 0 ? ` · ${st.turns} turns` : ''}
                  {meta ? ` · ${meta}` : ''}
                </span>
              </button>
            );
          })}
        </div>
      )}
    </section>
  );
}

export function SessionUsageRowMeta({ session }: { session: SessionSummary }) {
  const turns = session.session_turns_counted ?? 0;
  const inTok = session.session_input_tokens ?? 0;
  const outTok = session.session_output_tokens ?? 0;
  const call1 = session.call1_input_tokens ?? 0;
  const hit = sessionCacheHitPercent(session);
  const badges = sessionAnomalyBadges(session);
  const footprint = formatRecallFootprint(
    session.recall_footprint_bytes ?? 0,
    session.recall_footprint_tokens ?? 0,
    session.recall_skipped_count ?? 0,
  );
  const hasUsage = turns > 0 || inTok > 0 || outTok > 0;
  if (!hasUsage && badges.length === 0 && !footprint) return null;

  return (
    <div
      className="session-row-meta"
      style={{ flexDirection: 'column', alignItems: 'flex-start', gap: 4, marginTop: 4 }}
    >
      {badges.length > 0 ? (
        <div className="tag-row" style={{ flexWrap: 'wrap' }}>
          {badges.map((b) => (
            <span key={b.label} className={`tag ${b.kind}`} title={b.title}>
              {b.label}
            </span>
          ))}
          {session.last_model ? (
            <span className="tag measure" title="Last active coding model">
              {session.last_model}
            </span>
          ) : null}
        </div>
      ) : session.last_model ? (
        <div className="tag-row">
          <span className="tag measure" title="Last active coding model">
            {session.last_model}
          </span>
        </div>
      ) : null}
      <span className="field-hint measure" style={{ lineHeight: 1.4 }}>
        {hasUsage ? (
          <>
            {call1 > 0 ? (
              <>
                <span className="nowrap">Call-1 {formatCompactTokens(call1)}</span> ·{' '}
              </>
            ) : null}
            <span className="nowrap">
              {formatCompactTokens(inTok)} in / {formatCompactTokens(outTok)} out
            </span>
            {hit !== null ? (
              <>
                {' '}
                · <span className="nowrap">{hit}% cache hit</span>
              </>
            ) : null}
            {session.session_reported_cost_usd != null ? (
              <>
                {' '}
                · <span className="nowrap">${session.session_reported_cost_usd.toFixed(4)}</span>
              </>
            ) : null}
          </>
        ) : null}
        {hasUsage && footprint ? ' · ' : null}
        {footprint ? <span className="nowrap">Recall {footprint}</span> : null}
      </span>
    </div>
  );
}

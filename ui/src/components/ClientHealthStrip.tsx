import {
  cacheHitPercent,
  formatCompactTokens,
  formatRecallFootprint,
  sessionAnomalyBadges,
  sessionCacheHitPercent,
} from '../controllers/clientUsageModel';
import type { ClientUsageStat, SessionSummary } from '../types';

const BAR_SEGMENTS = 24;

function buildHealthSegments(
  stat: ClientUsageStat,
  cacheHit: number | null,
): Array<{ id: string; kind: 'ok' | 'warn' | 'drop' | 'idle' }> {
  const kinds: Array<'ok' | 'warn' | 'drop' | 'idle'> =
    stat.turns === 0 && stat.sessions === 0
      ? Array.from({ length: BAR_SEGMENTS }, () => 'idle')
      : (() => {
          const dropCount =
            stat.turns > 0
              ? Math.min(4, Math.round((stat.cache_drop_count / Math.max(1, stat.turns)) * 40))
              : 0;
          const warnCount =
            stat.sessions > 0
              ? Math.min(
                  4,
                  Math.round((stat.heavy_call1_sessions / Math.max(1, stat.sessions)) * 12),
                )
              : 0;
          const activeSegs =
            cacheHit !== null
              ? Math.max(2, Math.round((cacheHit / 100) * BAR_SEGMENTS))
              : Math.min(BAR_SEGMENTS, Math.max(4, stat.sessions * 2));
          const okCount = Math.max(0, activeSegs - dropCount - warnCount);
          const idleCount = Math.max(0, BAR_SEGMENTS - okCount - warnCount - dropCount);
          return [
            ...Array.from({ length: idleCount }, () => 'idle' as const),
            ...Array.from({ length: okCount }, () => 'ok' as const),
            ...Array.from({ length: warnCount }, () => 'warn' as const),
            ...Array.from({ length: dropCount }, () => 'drop' as const),
          ];
        })();
  return kinds.map((kind, slot) => ({ id: `${stat.client}-slot-${slot + 1}`, kind }));
}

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
        <span className="field-hint">Local-only passive hook telemetry · click card to filter</span>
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
        <div style={{ padding: 'var(--space-sm) var(--space-md)' }}>
          <span className="field-hint">
            No client session usage recorded yet — token &amp; cache health appear automatically on
            Turn End.
          </span>
        </div>
      ) : (
        <div className="client-health-grid">
          {stats.map((st) => {
            const hit = cacheHitPercent(
              st.input_tokens,
              st.cache_read_tokens,
              st.cache_creation_tokens,
            );
            const selected = activeClient === st.client;
            const segments = buildHealthSegments(st, hit);
            const recallLabel = formatRecallFootprint(
              st.recall_footprint_bytes,
              st.recall_footprint_tokens,
              st.recall_skipped_count,
            );

            return (
              <button
                key={st.client}
                type="button"
                className="client-health-card"
                aria-pressed={selected}
                onClick={() => onSelectClient(selected ? '' : st.client)}
              >
                <div className="client-health-top">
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

                <div className="health-bars" aria-hidden="true">
                  {segments.map((seg) => (
                    <span
                      key={seg.id}
                      className={
                        seg.kind === 'idle' ? 'health-seg' : `health-seg health-seg--${seg.kind}`
                      }
                    />
                  ))}
                </div>

                <div className="kv-grid">
                  <span className="kv-pair">
                    <span className="kv-k">Sessions</span>
                    <span className="kv-v">{st.sessions.toLocaleString()}</span>
                  </span>
                  {st.turns > 0 ? (
                    <span className="kv-pair">
                      <span className="kv-k">Turns</span>
                      <span className="kv-v">{st.turns.toLocaleString()}</span>
                    </span>
                  ) : null}
                  {st.input_tokens > 0 ? (
                    <span className="kv-pair">
                      <span className="kv-k">Input</span>
                      <span className="kv-v">{formatCompactTokens(st.input_tokens)}</span>
                    </span>
                  ) : null}
                  {st.output_tokens > 0 ? (
                    <span className="kv-pair">
                      <span className="kv-k">Output</span>
                      <span className="kv-v">{formatCompactTokens(st.output_tokens)}</span>
                    </span>
                  ) : null}
                  {st.reported_cost_usd != null && st.reported_cost_usd > 0 ? (
                    <span className="kv-pair">
                      <span className="kv-k">Cost</span>
                      <span className="kv-v">${st.reported_cost_usd.toFixed(2)}</span>
                    </span>
                  ) : null}
                  {recallLabel ? (
                    <span className="kv-pair">
                      <span className="kv-k">Recall</span>
                      <span className="kv-v">{recallLabel}</span>
                    </span>
                  ) : null}
                </div>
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
      style={{ flexDirection: 'column', alignItems: 'stretch', gap: 6, marginTop: 4 }}
    >
      {badges.length > 0 || session.last_model ? (
        <div className="tag-row" style={{ flexWrap: 'wrap' }}>
          {badges.map((b) => (
            <span key={b.label} className={`tag ${b.kind}`} data-tooltip={b.title}>
              {b.label}
            </span>
          ))}
          {session.last_model ? (
            <span className="tag measure" data-tooltip="Last active coding model">
              {session.last_model}
            </span>
          ) : null}
        </div>
      ) : null}

      {hasUsage || footprint ? (
        <div className="session-kv">
          {call1 > 0 ? (
            <span className="kv-pair">
              <span className="kv-k">Call-1</span>
              <span className="kv-v">{formatCompactTokens(call1)}</span>
            </span>
          ) : null}
          {hit !== null ? (
            <span className="kv-pair">
              <span className="kv-k">Cache</span>
              <span className={`kv-v ${hit >= 80 ? 'kv-v--ok' : hit < 50 ? 'kv-v--danger' : 'kv-v--warn'}`}>
                {hit}% hit
              </span>
            </span>
          ) : null}
          {hasUsage ? (
            <span className="kv-pair">
              <span className="kv-k">In/Out</span>
              <span className="kv-v">
                {formatCompactTokens(inTok)} / {formatCompactTokens(outTok)}
              </span>
            </span>
          ) : null}
          {session.session_reported_cost_usd != null ? (
            <span className="kv-pair">
              <span className="kv-k">Cost</span>
              <span className="kv-v">${session.session_reported_cost_usd.toFixed(4)}</span>
            </span>
          ) : null}
          {footprint ? (
            <span className="kv-pair" style={{ gridColumn: '1 / -1' }}>
              <span className="kv-k">Recall</span>
              <span className="kv-v">{footprint}</span>
            </span>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

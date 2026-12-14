import type { ClientUsageStat, SessionSummary } from '../types';

export interface AnomalyBadge {
  kind: 'warn' | 'danger';
  label: string;
  title: string;
}

/**
 * Single source of truth for cache hit % across both Daemon Usage (Engine) and
 * Client Session Usage (Stream/Sessions). Handles inclusive input_tokens (OpenAI/
 * OpenRouter/Gemini/normalized Client usage) and Anthropic CLI exclusive input_tokens.
 */
export function cacheHitPercent(
  inputTokens: number | null | undefined,
  cacheRead: number | null | undefined,
  cacheCreation: number | null | undefined = 0,
): number | null {
  const read = Math.max(0, cacheRead ?? 0);
  if (read <= 0) return null;
  const input = Math.max(0, inputTokens ?? 0);
  const created = Math.max(0, cacheCreation ?? 0);
  const denom = read > input ? input + read + created : Math.max(input, read);
  return denom > 0 ? Math.min(100, Math.round((read / denom) * 100)) : null;
}

export function formatCacheTokens(
  inputTokens: number | null | undefined,
  cacheRead: number | null | undefined,
  cacheCreation: number | null | undefined = 0,
): string {
  const read = Math.max(0, cacheRead ?? 0);
  const created = Math.max(0, cacheCreation ?? 0);
  const parts: string[] = [];
  if (read > 0) {
    const pct = cacheHitPercent(inputTokens, read, created);
    parts.push(
      pct !== null
        ? `${read.toLocaleString()} cached (${pct}% hit)`
        : `${read.toLocaleString()} cached`,
    );
  }
  if (created > 0) {
    parts.push(`${created.toLocaleString()} cache write`);
  }
  return parts.join(' · ');
}

export function formatCompactTokens(tokens: number): string {
  const n = Math.max(0, Math.round(tokens));
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 10_000) return `${(n / 1_000).toFixed(1)}K`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(2)}K`;
  return String(n);
}

export function formatCompactBytes(bytes: number): string {
  const b = Math.max(0, Math.round(bytes));
  if (b >= 1024 * 1024) return `${(b / (1024 * 1024)).toFixed(1)} MB`;
  if (b >= 1024) return `${(b / 1024).toFixed(1)} KB`;
  return `${b} B`;
}

export function sessionCacheHitPercent(
  s: Pick<
    SessionSummary,
    'session_input_tokens' | 'session_cache_read_tokens' | 'session_cache_creation_tokens'
  >,
): number | null {
  return cacheHitPercent(
    s.session_input_tokens ?? 0,
    s.session_cache_read_tokens ?? 0,
    s.session_cache_creation_tokens ?? 0,
  );
}

export function sessionAnomalyBadges(s: SessionSummary): AnomalyBadge[] {
  const badges: AnomalyBadge[] = [];
  const call1 = s.call1_input_tokens ?? 0;
  if (s.heavy_call1 || call1 >= 25_000) {
    badges.push({
      kind: 'warn',
      label: 'Heavy Call-1',
      title: `First turn sent ${call1.toLocaleString()} input tokens (threshold: 25,000)`,
    });
  }
  const drops = s.cache_drop_count ?? 0;
  if (drops > 0) {
    badges.push({
      kind: 'danger',
      label: drops > 1 ? `Cache Drop ×${drops}` : 'Cache Drop',
      title: `${drops} turn(s) dropped below 50% cache hit with >= 10,000 uncached/write tokens`,
    });
  }
  const switches = s.model_switch_count ?? 0;
  if (switches > 0) {
    badges.push({
      kind: 'warn',
      label: switches > 1 ? `Model Switch ×${switches}` : 'Model Switch',
      title: `${switches} mid-session model switch(es) detected`,
    });
  }
  return badges;
}

export function formatRecallFootprint(bytes: number, tokens: number, skipped: number): string {
  const parts: string[] = [];
  if (bytes > 0 || tokens > 0) {
    parts.push(`~${tokens.toLocaleString()} tok (${formatCompactBytes(bytes)})`);
  }
  if (skipped > 0) {
    parts.push(`${skipped} skipped`);
  }
  return parts.join(' · ');
}

export function formatClientHealthMeta(stat: ClientUsageStat): string {
  const parts: string[] = [];
  if (stat.input_tokens > 0 || stat.output_tokens > 0) {
    parts.push(`${formatCompactTokens(stat.input_tokens)} in`);
    const hit = cacheHitPercent(
      stat.input_tokens,
      stat.cache_read_tokens,
      stat.cache_creation_tokens,
    );
    if (hit !== null) {
      parts.push(`${hit}% hit`);
    }
    if (stat.output_tokens > 0) {
      parts.push(`${formatCompactTokens(stat.output_tokens)} out`);
    }
  }
  if (stat.reported_cost_usd !== null && Number.isFinite(stat.reported_cost_usd)) {
    parts.push(`$${stat.reported_cost_usd.toFixed(4)}`);
  }
  const footprint = formatRecallFootprint(
    stat.recall_footprint_bytes,
    stat.recall_footprint_tokens,
    stat.recall_skipped_count,
  );
  if (footprint) {
    parts.push(`recall ${footprint}`);
  }
  return parts.join(' · ');
}

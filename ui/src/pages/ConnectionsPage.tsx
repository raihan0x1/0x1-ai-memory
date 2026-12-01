import { useCallback, useEffect, useState } from 'react';
import { api, DEFAULT_DAEMON_PORT, formatLocalTime, formatUtcTime } from '../api';
import { IconCopy } from '../components/Icons';
import { ModalDialog } from '../components/ModalDialog';
import type { ClientConnection, ConnectionPreview, UniversalMcpSnippets } from '../types';

interface ConnectionsPageProps {
  activePort?: number;
  onRunOnboarding?: () => void;
}

export function ConnectionsPage({
  activePort = DEFAULT_DAEMON_PORT,
  onRunOnboarding,
}: ConnectionsPageProps) {
  const [connections, setConnections] = useState<ClientConnection[]>([]);
  const [universal, setUniversal] = useState<UniversalMcpSnippets | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [preview, setPreview] = useState<ConnectionPreview | null>(null);
  const [disconnectTarget, setDisconnectTarget] = useState<ClientConnection | null>(null);
  const [modalError, setModalError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<{ kind: 'ok' | 'danger'; text: string } | null>(null);
  const [snippetTab, setSnippetTab] = useState<'http' | 'toml' | 'stdio'>('http');

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [cRes, uRes] = await Promise.all([api.connections(), api.universalSnippets()]);
      setConnections(cRes.connections);
      setUniversal(uRes);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to scan local clients');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  async function openPreview(clientId: string) {
    setFeedback(null);
    setModalError(null);
    try {
      const data = await api.previewConnect(clientId);
      setPreview(data);
    } catch (e) {
      setFeedback({
        kind: 'danger',
        text: `Failed to load config preview: ${e instanceof Error ? e.message : String(e)}`,
      });
    }
  }

  async function confirmConnect() {
    if (!preview) return;
    setBusyId(preview.client_id);
    setModalError(null);
    try {
      const { connection } = await api.connectClient(preview.client_id);
      setPreview(null);
      setFeedback({
        kind: 'ok',
        text: `Connected ${connection.display_name}. ${connection.manual_step_hint ?? 'Ready to share memory.'}`,
      });
      await load();
    } catch (e) {
      setModalError(`Connect failed: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusyId(null);
    }
  }

  async function confirmDisconnect() {
    if (!disconnectTarget) return;
    const target = disconnectTarget;
    setBusyId(target.client_id);
    setFeedback(null);
    setModalError(null);
    try {
      const { connection } = await api.disconnectClient(target.client_id);
      setDisconnectTarget(null);
      setFeedback({
        kind: 'ok',
        text: `Disconnected ${connection.display_name}. Config backup kept in ~/.0x1-memory/backups.`,
      });
      await load();
    } catch (e) {
      setModalError(`Disconnect failed: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusyId(null);
    }
  }

  async function handlePing(clientId: string) {
    setBusyId(clientId);
    setFeedback(null);
    try {
      const res = await api.pingClient(clientId);
      setFeedback({
        kind: res.ok ? 'ok' : 'danger',
        text: res.ok
          ? `MCP ping OK at ${res.mcp_url} and ${clientId} config is active.`
          : `MCP ping: ${res.mcp_ok ? 'OK' : 'failed'}, ${clientId} config: ${res.config_connected ? 'active' : 'not connected'}.`,
      });
      await load();
    } catch (e) {
      setFeedback({
        kind: 'danger',
        text: `Ping failed: ${e instanceof Error ? e.message : String(e)}`,
      });
    } finally {
      setBusyId(null);
    }
  }

  async function copyText(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      setFeedback({ kind: 'ok', text: 'Copied MCP config snippet to clipboard.' });
    } catch (e) {
      setFeedback({
        kind: 'danger',
        text: `Could not copy to clipboard: ${e instanceof Error ? e.message : String(e)}`,
      });
    }
  }

  const activeSnippet =
    snippetTab === 'http'
      ? (universal?.json_http ?? '')
      : snippetTab === 'toml'
        ? (universal?.toml_http ?? '')
        : (universal?.json_stdio ?? '');

  return (
    <div className="stack">
      <div className="page-head" style={{ marginBottom: 0 }}>
        <div>
          <h1 className="page-title">AI client connections</h1>
          <p className="page-subtitle">
            Auto-detected local clients. Preview exact config diffs and timestamped backups before
            connecting.
          </p>
        </div>
        <div className="head-actions">
          {onRunOnboarding ? (
            <button type="button" className="btn" onClick={onRunOnboarding}>
              Run onboarding
            </button>
          ) : null}
          <button type="button" className="btn" onClick={() => void load()}>
            Re-scan machine
          </button>
        </div>
      </div>

      {error ? (
        <div className="callout danger" role="alert">
          <span>Client scan error: {error}</span>
          <button type="button" className="btn btn-danger" onClick={() => void load()}>
            Retry
          </button>
        </div>
      ) : null}

      {feedback ? (
        <div
          className={`callout ${feedback.kind}`}
          role={feedback.kind === 'danger' ? 'alert' : 'status'}
        >
          {feedback.text}
        </div>
      ) : null}

      {loading ? (
        <div className="connections-grid" aria-busy="true">
          {[0, 1, 2, 3].map((i) => (
            <div key={i} className="panel">
              <div className="skeleton-row">
                <div className="skeleton-bar skeleton-bar--short" />
                <div className="skeleton-bar skeleton-bar--wide" />
              </div>
            </div>
          ))}
        </div>
      ) : (
        <div className="connections-grid">
          {connections.map((c) => (
            <section key={c.client_id} className="panel">
              <div className="panel-header">
                <div className="tag-row">
                  <h2 className="panel-title">{c.display_name}</h2>
                  <span className={`tag ${c.client_id}`}>{c.client_id}</span>
                </div>
                <span
                  className={`tag ${
                    c.connected
                      ? 'ok'
                      : c.port_mismatch
                        ? 'danger'
                        : c.detected
                          ? 'warn'
                          : ''
                  }`}
                >
                  {c.connected
                    ? 'Connected'
                    : c.port_mismatch
                      ? `Port mismatch (:${c.configured_port ?? '?'})`
                      : c.detected
                        ? 'Detected'
                        : 'Not found'}
                </span>
              </div>

              <div className="panel-body stack-sm">
                <p style={{ fontSize: 'var(--text-sm)', color: 'var(--color-ink-2)' }}>
                  {c.status_note}
                </p>

                {c.manual_step_hint ? (
                  <div className="callout warn">{c.manual_step_hint}</div>
                ) : null}

                {(() => {
                  const hbFormatted = formatLocalTime(c.last_heartbeat_at);
                  const evFormatted = formatLocalTime(c.last_event_at);
                  if (hbFormatted === evFormatted) {
                    const iso = c.last_event_at ?? c.last_heartbeat_at;
                    return (
                      <div className="stack-sm" style={{ gap: 'var(--space-2xs)' }}>
                        <span
                          className="field-hint measure"
                          title={iso ? formatUtcTime(iso) : undefined}
                        >
                          Last activity: {evFormatted}
                        </span>
                      </div>
                    );
                  }
                  return (
                    <div className="stack-sm" style={{ gap: 'var(--space-2xs)' }}>
                      <span
                        className="field-hint measure"
                        title={c.last_heartbeat_at ? formatUtcTime(c.last_heartbeat_at) : undefined}
                      >
                        Heartbeat: {hbFormatted}
                      </span>
                      <span
                        className="field-hint measure"
                        title={c.last_event_at ? formatUtcTime(c.last_event_at) : undefined}
                      >
                        Last event: {evFormatted}
                      </span>
                    </div>
                  );
                })()}

                <div className="head-actions card-actions" style={{ width: '100%' }}>
                  {!c.connected ? (
                    <button
                      type="button"
                      className="btn btn-primary"
                      disabled={busyId === c.client_id}
                      aria-busy={busyId === c.client_id}
                      onClick={() => void openPreview(c.client_id)}
                    >
                      {c.port_mismatch
                        ? `Reconnect to :${activePort}`
                        : 'Preview and connect'}
                    </button>
                  ) : (
                    <>
                      <button
                        type="button"
                        className="btn"
                        disabled={busyId === c.client_id}
                        onClick={() => void openPreview(c.client_id)}
                      >
                        Re-sync
                      </button>
                      <button
                        type="button"
                        className="btn"
                        disabled={busyId === c.client_id}
                        onClick={() => void handlePing(c.client_id)}
                      >
                        Test ping
                      </button>
                      <button
                        type="button"
                        className="btn btn-danger"
                        style={{ marginLeft: 'auto' }}
                        disabled={busyId === c.client_id}
                        onClick={() => {
                          setModalError(null);
                          setDisconnectTarget(c);
                        }}
                      >
                        Disconnect
                      </button>
                    </>
                  )}
                </div>
              </div>
            </section>
          ))}
        </div>
      )}

      <section className="panel">
        <div className="panel-header">
          <div>
            <h2 className="panel-title">Universal MCP (any other AI or IDE)</h2>
            <p className="field-hint">
              Connect Cursor, Windsurf, Cline, Zed, or custom agents to{' '}
              <span className="measure">{universal?.streamable_http_url}</span>
            </p>
          </div>
          <div className="head-actions">
            <fieldset className="seg-group" aria-label="Snippet format">
              <button
                type="button"
                className="seg-btn"
                aria-pressed={snippetTab === 'http'}
                onClick={() => setSnippetTab('http')}
              >
                HTTP JSON
              </button>
              <button
                type="button"
                className="seg-btn"
                aria-pressed={snippetTab === 'toml'}
                onClick={() => setSnippetTab('toml')}
              >
                TOML
              </button>
              <button
                type="button"
                className="seg-btn"
                aria-pressed={snippetTab === 'stdio'}
                onClick={() => setSnippetTab('stdio')}
              >
                Stdio fallback
              </button>
            </fieldset>
            <button type="button" className="btn" onClick={() => void copyText(activeSnippet)}>
              <IconCopy size={13} /> Copy
            </button>
          </div>
        </div>
        <div className="panel-body">
          <pre className="code-block">{activeSnippet}</pre>
        </div>
      </section>

      <ModalDialog
        open={Boolean(preview)}
        title={preview ? `Connect ${preview.display_name}` : 'Connect client'}
        onClose={() => {
          if (!busyId) {
            setModalError(null);
            setPreview(null);
          }
        }}
        preventClose={Boolean(busyId)}
        footer={
          <>
            <button
              type="button"
              className="btn"
              disabled={busyId !== null}
              onClick={() => {
                setModalError(null);
                setPreview(null);
              }}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-primary"
              disabled={busyId !== null}
              aria-busy={busyId !== null}
              onClick={() => void confirmConnect()}
            >
              {busyId ? 'Applying...' : 'Backup and connect'}
            </button>
          </>
        }
      >
        {preview ? (
          <div className="stack">
            {modalError ? (
              <div className="callout danger" role="alert">
                {modalError}
              </div>
            ) : null}
            <p>{preview.summary}</p>
            <div className="field">
              <span className="field-label">
                Planned changes (automatic backup saved to ~/.0x1-memory/backups/)
              </span>
              <pre className="code-block">{preview.diff_preview}</pre>
            </div>
            {preview.manual_step_hint ? (
              <div className="callout warn">{preview.manual_step_hint}</div>
            ) : null}
          </div>
        ) : null}
      </ModalDialog>

      <ModalDialog
        open={Boolean(disconnectTarget)}
        title={disconnectTarget ? `Disconnect ${disconnectTarget.display_name}?` : 'Disconnect client'}
        onClose={() => {
          if (!busyId) {
            setModalError(null);
            setDisconnectTarget(null);
          }
        }}
        preventClose={Boolean(busyId)}
        footer={
          <>
            <button
              type="button"
              className="btn"
              disabled={Boolean(busyId)}
              onClick={() => {
                setModalError(null);
                setDisconnectTarget(null);
              }}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-danger"
              disabled={Boolean(busyId)}
              aria-busy={Boolean(busyId)}
              onClick={() => void confirmDisconnect()}
            >
              {busyId ? 'Disconnecting...' : 'Disconnect client'}
            </button>
          </>
        }
      >
        {disconnectTarget ? (
          <div className="stack-sm">
            {modalError ? (
              <div className="callout danger" role="alert">
                {modalError}
              </div>
            ) : null}
            <p>
              This removes the 0x1-memory MCP server and lifecycle hook entries from{' '}
              <strong>{disconnectTarget.display_name}</strong>. Your existing memories remain intact,
              and a timestamped config backup is kept in{' '}
              <code className="measure">~/.0x1-memory/backups/</code>.
            </p>
            {disconnectTarget.config_paths.length > 0 ? (
              <pre className="code-block">{disconnectTarget.config_paths.join('\n')}</pre>
            ) : null}
          </div>
        ) : null}
      </ModalDialog>
    </div>
  );
}

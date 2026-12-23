import { useCallback, useEffect, useState, type FormEvent } from 'react';
import { api, formatLocalTime, formatUtcTime } from '../api';
import { ModalDialog } from './ModalDialog';
import { RimSelect } from './RimSelect';
import type {
  BackupsResponse,
  GeneratedAgeKey,
  ImportReport,
  Project,
  SyncRunReport,
  SyncStatusResponse,
  VaultVerifyReport,
} from '../types';

interface BackupSyncPanelProps {
  projects: Project[];
  daemonDataDir?: string;
  onDataChanged: () => Promise<void>;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export function BackupSyncPanel({
  projects,
  daemonDataDir,
  onDataChanged,
}: BackupSyncPanelProps) {
  const [backupsState, setBackupsState] = useState<BackupsResponse | null>(null);
  const [syncStatus, setSyncStatus] = useState<SyncStatusResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);

  // Backups
  const [creatingBackup, setCreatingBackup] = useState(false);
  const [backupSort, setBackupSort] = useState<{
    col: 'filename' | 'kind' | 'size' | 'created';
    dir: 'ascending' | 'descending';
  }>({ col: 'created', dir: 'descending' });
  const [backupSortAnnouncement, setBackupSortAnnouncement] = useState('');
  const [backupNotice, setBackupNotice] = useState<{ kind: 'ok' | 'danger'; text: string } | null>(
    null,
  );

  // Portable Export / Import
  const [exportProjectId, setExportProjectId] = useState('');
  const [exportFormat, setExportFormat] = useState<'json' | 'jsonl'>('json');
  const [includeRecallStats, setIncludeRecallStats] = useState(true);
  const [includeTombstones, setIncludeTombstones] = useState(false);
  const [includeLocalOnly, setIncludeLocalOnly] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [exportNotice, setExportNotice] = useState<{ kind: 'ok' | 'danger'; text: string } | null>(
    null,
  );

  const [importFilename, setImportFilename] = useState('');
  const [importPayload, setImportPayload] = useState('');
  const [importing, setImporting] = useState(false);
  const [importReport, setImportReport] = useState<ImportReport | null>(null);
  const [importError, setImportError] = useState<string | null>(null);

  // Sync Vault & age E2EE
  const [syncEnabled, setSyncEnabled] = useState(false);
  const [vaultDir, setVaultDir] = useState('');
  const [remoteUrl, setRemoteUrl] = useState('');
  const [branch, setBranch] = useState('main');
  const [syncRecallStats, setSyncRecallStats] = useState(false);
  const [encryptionEnabled, setEncryptionEnabled] = useState(false);
  const [keyPath, setKeyPath] = useState('');

  const [savingSync, setSavingSync] = useState(false);
  const [runningSync, setRunningSync] = useState(false);
  const [verifyingSync, setVerifyingSync] = useState(false);
  const [syncNotice, setSyncNotice] = useState<{
    kind: 'ok' | 'warn' | 'danger';
    text: string;
  } | null>(null);
  const [syncReport, setSyncReport] = useState<SyncRunReport | null>(null);
  const [verifyReport, setVerifyReport] = useState<VaultVerifyReport | null>(null);

  // Key Modals
  const [genKeyModalOpen, setGenKeyModalOpen] = useState(false);
  const [genKeyForce, setGenKeyForce] = useState(false);
  const [generatingKey, setGeneratingKey] = useState(false);
  const [generatedKey, setGeneratedKey] = useState<GeneratedAgeKey | null>(null);
  const [keyCopied, setKeyCopied] = useState(false);

  const [importKeyModalOpen, setImportKeyModalOpen] = useState(false);
  const [importKeyInput, setImportKeyInput] = useState('');
  const [importingKey, setImportingKey] = useState(false);

  const applySyncDraft = useCallback((st: SyncStatusResponse) => {
    setSyncEnabled(st.config.enabled);
    setVaultDir(st.config.vault_dir);
    setRemoteUrl(st.config.remote_url);
    setBranch(st.config.branch || 'main');
    setSyncRecallStats(st.config.include_recall_stats);
    setEncryptionEnabled(st.config.encryption_enabled);
    setKeyPath(st.config.encryption_key_path);
  }, []);

  const loadAll = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const [bk, st] = await Promise.all([api.backups(), api.syncStatus()]);
      setBackupsState(bk);
      setSyncStatus(st);
      applySyncDraft(st);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : 'Failed to load backup & sync state');
    } finally {
      setLoading(false);
    }
  }, [applySyncDraft]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  async function handleCreateBackup() {
    setCreatingBackup(true);
    setBackupNotice(null);
    try {
      const res = await api.createBackup({ kind: 'manual', keep: 10 });
      setBackupNotice({
        kind: 'ok',
        text: `Snapshot created: ${res.backup.filename} (${formatBytes(res.backup.size_bytes)}, pruned ${res.pruned})`,
      });
      const bk = await api.backups();
      setBackupsState(bk);
    } catch (e) {
      setBackupNotice({
        kind: 'danger',
        text: e instanceof Error ? e.message : 'Failed to create backup',
      });
    } finally {
      setCreatingBackup(false);
    }
  }

  async function handleDownloadExport() {
    setExporting(true);
    setExportNotice(null);
    try {
      const { filename, blob } = await api.downloadExport({
        project_id: exportProjectId || undefined,
        format: exportFormat,
        include_recall_stats: includeRecallStats,
        include_tombstones: includeTombstones,
        include_local_only: includeLocalOnly,
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = filename;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
      setExportNotice({
        kind: 'ok',
        text: `Downloaded portable export (${filename}, ${formatBytes(blob.size)}).`,
      });
    } catch (e) {
      setExportNotice({
        kind: 'danger',
        text: e instanceof Error ? e.message : 'Export failed',
      });
    } finally {
      setExporting(false);
    }
  }

  async function handleSelectImportFile(file: File | undefined) {
    setImportReport(null);
    setImportError(null);
    if (!file) {
      setImportFilename('');
      setImportPayload('');
      return;
    }
    try {
      const text = await file.text();
      setImportFilename(file.name);
      setImportPayload(text);
    } catch (e) {
      setImportError(e instanceof Error ? e.message : 'Could not read selected file');
    }
  }

  async function handleImport(dryRun: boolean) {
    if (!importPayload.trim()) {
      setImportError('Choose a .json or .jsonl export bundle first.');
      return;
    }
    setImporting(true);
    setImportError(null);
    setImportReport(null);
    try {
      const report = await api.importBundle({
        payload: importPayload,
        dry_run: dryRun,
      });
      setImportReport(report);
      if (!dryRun) {
        await Promise.all([onDataChanged(), api.backups().then(setBackupsState)]);
      }
    } catch (e) {
      setImportError(e instanceof Error ? e.message : 'Import failed');
    } finally {
      setImporting(false);
    }
  }

  const syncDirty =
    !!syncStatus &&
    (syncEnabled !== syncStatus.config.enabled ||
      vaultDir.trim() !== syncStatus.config.vault_dir ||
      remoteUrl.trim() !== syncStatus.config.remote_url ||
      branch.trim() !== syncStatus.config.branch ||
      syncRecallStats !== syncStatus.config.include_recall_stats ||
      encryptionEnabled !== syncStatus.config.encryption_enabled ||
      keyPath.trim() !== syncStatus.config.encryption_key_path);

  async function saveDraftConfigIfDirty(): Promise<SyncStatusResponse | null> {
    if (!syncDirty) return syncStatus;
    const saved = await api.saveSyncConfig({
      enabled: syncEnabled,
      vault_dir: vaultDir.trim(),
      remote_url: remoteUrl.trim(),
      branch: branch.trim() || 'main',
      include_recall_stats: syncRecallStats,
      encryption_enabled: encryptionEnabled,
      encryption_key_path: keyPath.trim(),
    });
    setSyncStatus(saved);
    applySyncDraft(saved);
    return saved;
  }

  async function handleSaveSyncConfig(e: FormEvent) {
    e.preventDefault();
    setSavingSync(true);
    setSyncNotice(null);
    try {
      const saved = await saveDraftConfigIfDirty();
      setSyncNotice({
        kind: 'ok',
        text: saved?.config.encryption_enabled
          ? `Sync settings saved with age E2EE (${saved.key_public ?? 'key active'}).`
          : 'Sync settings saved.',
      });
    } catch (err) {
      setSyncNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to save sync config',
      });
    } finally {
      setSavingSync(false);
    }
  }

  async function handleRunSync(dryRun: boolean) {
    setRunningSync(true);
    setSyncNotice(null);
    setSyncReport(null);
    setVerifyReport(null);
    try {
      await saveDraftConfigIfDirty();
      const rep = await api.runSync({ pull: true, push: true, dry_run: dryRun });
      setSyncReport(rep);
      const updatedStatus = await api.syncStatus();
      setSyncStatus(updatedStatus);
      applySyncDraft(updatedStatus);
      if (!dryRun) {
        await Promise.all([onDataChanged(), api.backups().then(setBackupsState)]);
      }
      setSyncNotice({
        kind: 'ok',
        text: dryRun ? 'Sync dry-run completed.' : 'Sync completed.',
      });
    } catch (err) {
      setSyncNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Sync run failed',
      });
    } finally {
      setRunningSync(false);
    }
  }

  async function handleVerifyVault() {
    setVerifyingSync(true);
    setSyncNotice(null);
    setVerifyReport(null);
    try {
      await saveDraftConfigIfDirty();
      const rep = await api.verifySync();
      setVerifyReport(rep);
      setSyncNotice({
        kind: rep.ok ? 'ok' : 'danger',
        text: rep.ok
          ? `Vault verified cleanly (${rep.projects_checked} projects, ${rep.memories_checked} memories).`
          : `Vault verification found ${rep.issues.length} issue(s).`,
      });
    } catch (err) {
      setSyncNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Vault verification failed',
      });
    } finally {
      setVerifyingSync(false);
    }
  }

  async function handleGenerateKey() {
    setGeneratingKey(true);
    setKeyCopied(false);
    try {
      const gen = await api.generateSyncKey({
        force: genKeyForce,
        key_path: keyPath.trim() || undefined,
      });
      setGeneratedKey(gen);
      const st = await api.syncStatus();
      setSyncStatus(st);
      setKeyPath(gen.key_path);
      setSyncNotice({
        kind: 'ok',
        text: `Generated age key ${gen.public_key}. Copy the secret key from the modal before closing.`,
      });
    } catch (err) {
      setSyncNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to generate age key',
      });
      setGenKeyModalOpen(false);
    } finally {
      setGeneratingKey(false);
    }
  }

  async function handleImportKey() {
    if (!importKeyInput.trim()) return;
    setImportingKey(true);
    try {
      const res = await api.importSyncKey({
        secret_key: importKeyInput,
        key_path: keyPath.trim() || undefined,
      });
      setImportKeyModalOpen(false);
      setImportKeyInput('');
      const st = await api.syncStatus();
      setSyncStatus(st);
      setKeyPath(res.key_path);
      setSyncNotice({
        kind: 'ok',
        text: `Imported age key (${res.public_key}) -> ${res.key_path}`,
      });
    } catch (err) {
      setSyncNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to import age key',
      });
    } finally {
      setImportingKey(false);
    }
  }

  const projectOptions = [
    { value: '', label: 'All eligible projects + global' },
    ...projects.map((p) => ({ value: p.id, label: p.name, meta: p.privacy_mode })),
  ];

  const formatOptions = [
    { value: 'json', label: 'JSON bundle (.json)', meta: 'portable' },
    { value: 'jsonl', label: 'JSON Lines (.jsonl)', meta: 'streaming' },
  ];

  const syncBusy = savingSync || runningSync || verifyingSync;

  return (
    <>
      <section className="panel" aria-labelledby="backup-sync-heading">
        <div className="panel-header">
          <div>
            <h2 className="panel-title" id="backup-sync-heading">
              Backups, Portable Export &amp; Encrypted Sync
            </h2>
            <p className="field-hint">
              Atomic SQLite snapshots (VACUUM INTO), laptop migration bundles (schema v1), and
              cross-device per-memory Git/GitHub sync with optional age E2EE.
            </p>
          </div>
          <div className="head-actions">
            {syncStatus ? (
              <>
                <span className={`tag ${syncStatus.config.enabled ? 'ok' : ''}`}>
                  {syncStatus.config.enabled ? 'Sync configured' : 'Sync inactive'}
                </span>
                <span className={`tag ${syncStatus.config.encryption_enabled ? 'accent' : ''}`}>
                  {syncStatus.config.encryption_enabled ? 'age E2EE' : 'Plaintext JSON'}
                </span>
              </>
            ) : null}
          </div>
        </div>

        <div className="panel-body stack">
          {loading ? (
            <div className="skeleton-row" aria-busy="true">
              <div className="skeleton-bar skeleton-bar--short" />
              <div className="skeleton-bar skeleton-bar--wide" />
            </div>
          ) : null}

          {loadError ? (
            <div className="callout danger" role="alert">
              <span>{loadError}</span>
              <button type="button" className="btn" onClick={() => void loadAll()}>
                Retry
              </button>
            </div>
          ) : null}

          {!loading && !loadError ? (
            <>
              {/* Section 1: Local Atomic Backups */}
              <fieldset className="engine-fieldset stack-sm">
                <legend>Local Disaster Backups (VACUUM INTO)</legend>
                <div className="head-actions" style={{ justifyContent: 'space-between', alignItems: 'center' }}>
                  <p className="field-hint measure">
                    Directory: {backupsState?.backups_dir || `${daemonDataDir ?? '~/.0x1-memory'}/backups`}
                  </p>
                  <button
                    type="button"
                    className="btn"
                    disabled={creatingBackup}
                    aria-busy={creatingBackup}
                    onClick={() => void handleCreateBackup()}
                  >
                    {creatingBackup ? 'Creating…' : 'Create snapshot'}
                  </button>
                </div>

                {backupNotice ? (
                  <div
                    className={`callout ${backupNotice.kind}`}
                    role={backupNotice.kind === 'danger' ? 'alert' : 'status'}
                  >
                    {backupNotice.text}
                  </div>
                ) : null}

                {backupsState && backupsState.backups.length > 0 ? (
                  <section className="table-wrap" aria-label="Local database snapshots">
                    <div className="visually-hidden" role="status">
                      {backupSortAnnouncement}
                    </div>
                    <table className="table">
                      <caption className="visually-hidden">Local SQLite database snapshots</caption>
                      <thead>
                        <tr>
                          {(
                            [
                              ['filename', 'Filename'],
                              ['kind', 'Kind'],
                              ['size', 'Size'],
                              ['created', 'Created'],
                            ] as const
                          ).map(([col, label]) => (
                            <th
                              key={col}
                              scope="col"
                              aria-sort={backupSort.col === col ? backupSort.dir : undefined}
                            >
                              <button
                                type="button"
                                className="sort-btn"
                                aria-description="Sortable"
                                onClick={() => {
                                  setBackupSort((prev) => {
                                    const nextDir =
                                      prev.col === col && prev.dir === 'ascending'
                                        ? 'descending'
                                        : 'ascending';
                                    setBackupSortAnnouncement(
                                      `Sorted snapshots by ${label}, ${nextDir}`,
                                    );
                                    return { col, dir: nextDir };
                                  });
                                }}
                              >
                                {label}
                                <span className="sort-indicator" aria-hidden="true">
                                  {backupSort.col === col
                                    ? backupSort.dir === 'ascending'
                                      ? '↑'
                                      : '↓'
                                    : '↕'}
                                </span>
                              </button>
                            </th>
                          ))}
                        </tr>
                      </thead>
                      <tbody>
                        {[...backupsState.backups]
                          .sort((a, b) => {
                            const collator = new Intl.Collator(undefined, {
                              numeric: true,
                              sensitivity: 'base',
                            });
                            const factor = backupSort.dir === 'ascending' ? 1 : -1;
                            if (backupSort.col === 'filename') {
                              return factor * collator.compare(a.filename, b.filename);
                            }
                            if (backupSort.col === 'kind') {
                              return factor * collator.compare(a.kind, b.kind);
                            }
                            if (backupSort.col === 'size') {
                              return factor * (a.size_bytes - b.size_bytes);
                            }
                            return factor * (Date.parse(a.created_at) - Date.parse(b.created_at));
                          })
                          .slice(0, 8)
                          .map((b) => (
                            <tr key={b.path}>
                              <td className="measure">{b.filename}</td>
                              <td>
                                <span className="tag">{b.kind}</span>
                              </td>
                              <td className="measure">{formatBytes(b.size_bytes)}</td>
                              <td className="measure" title={formatUtcTime(b.created_at)}>
                                {formatLocalTime(b.created_at)}
                              </td>
                            </tr>
                          ))}
                      </tbody>
                    </table>
                  </section>
                ) : (
                  <div className="empty-state">
                    <p>No database snapshots found yet. Create one before major migrations.</p>
                  </div>
                )}
              </fieldset>

              {/* Section 2: Portable Export / Import */}
              <fieldset className="engine-fieldset stack-sm">
                <legend>Portable Export &amp; Import (schema_version: 1)</legend>
                <div className="grid-2">
                  <div className="field">
                    <label htmlFor="exp-project">Project filter</label>
                    <RimSelect
                      id="exp-project"
                      ariaLabel="Export project filter"
                      fullWidth
                      disabled={exporting}
                      value={exportProjectId}
                      options={projectOptions}
                      onChange={setExportProjectId}
                    />
                  </div>
                  <div className="field">
                    <label htmlFor="exp-format">Export format</label>
                    <RimSelect
                      id="exp-format"
                      ariaLabel="Export format"
                      fullWidth
                      disabled={exporting}
                      value={exportFormat}
                      options={formatOptions}
                      onChange={(v) => setExportFormat(v === 'jsonl' ? 'jsonl' : 'json')}
                    />
                  </div>
                </div>

                <div className="head-actions" style={{ flexWrap: 'wrap', gap: 'var(--space-md)' }}>
                  <label className="rim-check-label" htmlFor="exp-recall">
                    <input
                      id="exp-recall"
                      type="checkbox"
                      className="rim-check"
                      checked={includeRecallStats}
                      onChange={(e) => setIncludeRecallStats(e.target.checked)}
                    />
                    <span>Include recall statistics</span>
                  </label>
                  <label className="rim-check-label" htmlFor="exp-tombstones">
                    <input
                      id="exp-tombstones"
                      type="checkbox"
                      className="rim-check"
                      checked={includeTombstones}
                      onChange={(e) => setIncludeTombstones(e.target.checked)}
                    />
                    <span>Include deleted tombstones</span>
                  </label>
                  <label className="rim-check-label" htmlFor="exp-local">
                    <input
                      id="exp-local"
                      type="checkbox"
                      className="rim-check"
                      checked={includeLocalOnly}
                      onChange={(e) => setIncludeLocalOnly(e.target.checked)}
                    />
                    <span>Include local_only projects</span>
                  </label>
                </div>

                <div className="head-actions" style={{ alignItems: 'center' }}>
                  <button
                    type="button"
                    className="btn btn-primary"
                    disabled={exporting}
                    aria-busy={exporting}
                    onClick={() => void handleDownloadExport()}
                  >
                    {exporting ? 'Exporting…' : 'Download export'}
                  </button>
                  <p className="field-hint">
                    Excludes settings/API keys, raw events, and vectors (re-scrubbed automatically).
                  </p>
                </div>

                {exportNotice ? (
                  <div
                    className={`callout ${exportNotice.kind}`}
                    role={exportNotice.kind === 'danger' ? 'alert' : 'status'}
                  >
                    {exportNotice.text}
                  </div>
                ) : null}

                <div className="stack-sm" style={{ paddingTop: 'var(--space-sm)', borderTop: '1px solid var(--color-rule-2)' }}>
                  <div className="field">
                    <label htmlFor="imp-file">Import bundle (.json or .jsonl)</label>
                    <input
                      id="imp-file"
                      type="file"
                      accept=".json,.jsonl,.ndjson,application/json"
                      disabled={importing}
                      onChange={(e) => void handleSelectImportFile(e.target.files?.[0])}
                    />
                    <span className="field-hint measure">
                      {importFilename
                        ? `Loaded: ${importFilename} (${formatBytes(importPayload.length)})`
                        : 'Select an exported bundle to preview LWW merge or import into this machine.'}
                    </span>
                  </div>
                  <div className="head-actions">
                    <button
                      type="button"
                      className="btn"
                      disabled={importing || !importPayload.trim()}
                      aria-busy={importing}
                      onClick={() => void handleImport(true)}
                    >
                      Dry-run preview
                    </button>
                    <button
                      type="button"
                      className="btn btn-primary"
                      disabled={importing || !importPayload.trim()}
                      aria-busy={importing}
                      onClick={() => void handleImport(false)}
                    >
                      {importing ? 'Importing…' : 'Import bundle'}
                    </button>
                  </div>

                  {importError ? (
                    <div className="callout danger" role="alert">
                      {importError}
                    </div>
                  ) : null}

                  {importReport ? (
                    <div className="callout ok" role="status">
                      <div className="stack-sm">
                        <strong>
                          {importReport.dry_run ? 'Dry-run preview' : 'Import completed'}
                        </strong>
                        <span className="measure">
                          Projects: {importReport.projects_matched} matched, {importReport.projects_created} created · Memories: {importReport.memories_inserted} inserted, {importReport.memories_updated} updated, {importReport.memories_tombstoned} tombstoned, {importReport.memories_skipped_older} skipped (older)
                        </span>
                        {importReport.backup_path ? (
                          <span className="field-hint measure">
                            Safety snapshot: {importReport.backup_path}
                          </span>
                        ) : null}
                        {importReport.embeddings_queued_hint > 0 ? (
                          <span className="field-hint">
                            FTS5 search ready immediately; {importReport.embeddings_queued_hint} vector(s) queued for automatic local embedding.
                          </span>
                        ) : null}
                      </div>
                    </div>
                  ) : null}
                </div>
              </fieldset>

              {/* Section 3: Cross-Device Vault Sync & age E2EE */}
              <form onSubmit={handleSaveSyncConfig}>
                <fieldset className="engine-fieldset stack-sm">
                  <legend>Cross-Device Git / GitHub Vault Sync &amp; age E2EE</legend>
                {syncDirty ? <p className="field-hint">Unsaved sync changes</p> : null}

                {syncStatus ? (
                  <div className="daemon-meta-grid">
                    <div className="daemon-meta-item">
                      <span className="field-hint">Vault contents</span>
                      <span className="measure">
                        {syncStatus.vault_project_files} projects · {syncStatus.vault_memory_files} memories ({syncStatus.vault_encrypted_files} encrypted)
                      </span>
                    </div>
                    <div className="daemon-meta-item">
                      <span className="field-hint">age public key</span>
                      <span className="measure">
                        {syncStatus.key_public ?? (syncStatus.key_exists ? 'unreadable key' : 'no key yet')}
                      </span>
                    </div>
                    <div className="daemon-meta-item">
                      <span className="field-hint">Last sync</span>
                      <span
                        className="measure"
                        title={
                          syncStatus.config.last_sync_at
                            ? formatUtcTime(syncStatus.config.last_sync_at)
                            : undefined
                        }
                      >
                        {formatLocalTime(syncStatus.config.last_sync_at)}
                      </span>
                    </div>
                    <div className="daemon-meta-item">
                      <span className="field-hint">Git status</span>
                      <span className="measure">
                        {syncStatus.git_initialized
                          ? `branch ${syncStatus.git_branch ?? syncStatus.config.branch}`
                          : 'not initialized'}
                      </span>
                    </div>
                  </div>
                ) : null}

                <div className="grid-2">
                  <div className="field">
                    <label htmlFor="sync-vault-dir">Vault directory</label>
                    <input
                      id="sync-vault-dir"
                      type="text"
                      className="input input--mono"
                      spellCheck={false}
                      value={vaultDir}
                      disabled={syncBusy}
                      onChange={(e) => setVaultDir(e.target.value)}
                    />
                  </div>
                  <div className="field">
                    <label htmlFor="sync-remote">Private Git remote URL (optional)</label>
                    <input
                      id="sync-remote"
                      type="text"
                      className="input input--mono"
                      spellCheck={false}
                      placeholder="git@github.com:you/my-memory-vault.git"
                      value={remoteUrl}
                      disabled={syncBusy}
                      onChange={(e) => setRemoteUrl(e.target.value)}
                    />
                    <span className="field-hint">
                      Public GitHub repositories and GitHub Gists are blocked automatically.
                    </span>
                  </div>
                </div>

                <div className="grid-2">
                  <div className="field">
                    <label htmlFor="sync-branch">Git branch</label>
                    <input
                      id="sync-branch"
                      type="text"
                      className="input input--mono"
                      spellCheck={false}
                      value={branch}
                      disabled={syncBusy}
                      onChange={(e) => setBranch(e.target.value)}
                    />
                  </div>
                  <div className="field">
                    <label htmlFor="sync-key-path">age private key file (must stay outside vault)</label>
                    <input
                      id="sync-key-path"
                      type="text"
                      className="input input--mono"
                      spellCheck={false}
                      value={keyPath}
                      disabled={syncBusy}
                      onChange={(e) => setKeyPath(e.target.value)}
                    />
                  </div>
                </div>

                <div className="head-actions" style={{ flexWrap: 'wrap', gap: 'var(--space-md)' }}>
                  <label className="rim-check-label" htmlFor="sync-enabled">
                    <input
                      id="sync-enabled"
                      type="checkbox"
                      className="rim-check"
                      checked={syncEnabled}
                      disabled={syncBusy}
                      onChange={(e) => setSyncEnabled(e.target.checked)}
                    />
                    <span>Enable vault sync</span>
                  </label>
                  <label className="rim-check-label" htmlFor="sync-encrypt">
                    <input
                      id="sync-encrypt"
                      type="checkbox"
                      className="rim-check"
                      checked={encryptionEnabled}
                      disabled={syncBusy}
                      onChange={(e) => setEncryptionEnabled(e.target.checked)}
                    />
                    <span>Encrypt files with age X25519 (*.json.age)</span>
                  </label>
                  <label className="rim-check-label" htmlFor="sync-recall">
                    <input
                      id="sync-recall"
                      type="checkbox"
                      className="rim-check"
                      checked={syncRecallStats}
                      disabled={syncBusy}
                      onChange={(e) => setSyncRecallStats(e.target.checked)}
                    />
                    <span>Sync recall stats</span>
                  </label>
                </div>

                <div className="head-actions" style={{ flexWrap: 'wrap' }}>
                  <button
                    type="submit"
                    className="btn"
                    disabled={syncBusy || !syncDirty}
                    aria-busy={savingSync}
                  >
                    {savingSync ? 'Saving…' : 'Save sync config'}
                  </button>
                  <button
                    type="button"
                    className="btn btn-primary"
                    disabled={syncBusy}
                    aria-busy={runningSync}
                    onClick={() => void handleRunSync(false)}
                  >
                    {runningSync ? 'Syncing…' : 'Sync now'}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={syncBusy}
                    onClick={() => void handleRunSync(true)}
                  >
                    Dry-run sync
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={syncBusy}
                    aria-busy={verifyingSync}
                    onClick={() => void handleVerifyVault()}
                  >
                    {verifyingSync ? 'Verifying…' : 'Verify vault'}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={syncBusy}
                    onClick={() => {
                      setGeneratedKey(null);
                      setGenKeyForce(syncStatus?.key_exists ?? false);
                      setGenKeyModalOpen(true);
                    }}
                  >
                    Generate age key
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={syncBusy}
                    onClick={() => setImportKeyModalOpen(true)}
                  >
                    Import age key
                  </button>
                </div>

                {syncNotice ? (
                  <div
                    className={`callout ${syncNotice.kind}`}
                    role={syncNotice.kind === 'danger' ? 'alert' : 'status'}
                  >
                    {syncNotice.text}
                  </div>
                ) : null}

                {syncReport ? (
                  <div className="callout ok" role="status">
                    <span className="measure">{syncReport.message}</span>
                  </div>
                ) : null}

                {verifyReport ? (
                  <div
                    className={`callout ${verifyReport.ok ? 'ok' : 'danger'}`}
                    role={verifyReport.ok ? 'status' : 'alert'}
                  >
                    <div className="stack-sm">
                      <strong>
                        {verifyReport.ok ? 'Vault verification passed' : 'Vault verification failed'}
                      </strong>
                      <span className="measure">
                        Checked {verifyReport.projects_checked} projects, {verifyReport.memories_checked} memories · decrypt errors: {verifyReport.decryption_errors} · secret leaks: {verifyReport.secret_leaks} · private project leaks: {verifyReport.private_project_leaks}
                      </span>
                      {verifyReport.issues.map((issue) => (
                        <span key={issue} className="field-hint">
                          • {issue}
                        </span>
                      ))}
                    </div>
                  </div>
                ) : null}
                </fieldset>
              </form>
            </>
          ) : null}
        </div>
      </section>

      <ModalDialog
        open={genKeyModalOpen}
        title="Generate age X25519 Encryption Key"
        onClose={() => setGenKeyModalOpen(false)}
        footer={
          generatedKey ? (
            <button type="button" className="btn btn-primary" onClick={() => setGenKeyModalOpen(false)}>
              Done
            </button>
          ) : (
            <>
              <button type="button" className="btn" onClick={() => setGenKeyModalOpen(false)}>
                Cancel
              </button>
              <button
                type="button"
                className="btn btn-primary"
                disabled={generatingKey}
                aria-busy={generatingKey}
                onClick={() => void handleGenerateKey()}
              >
                {generatingKey ? 'Generating…' : 'Generate keypair'}
              </button>
            </>
          )
        }
      >
        {generatedKey ? (
          <div className="stack-sm">
            <div className="callout warn" role="status">
              Save this secret key in a password manager or encrypted backup. You will need it to
              decrypt your synced memories on a new machine.
            </div>
            <div className="field">
              <label htmlFor="gen-pub">Public key (recipient)</label>
              <input
                id="gen-pub"
                type="text"
                readOnly
                className="input input--mono"
                value={generatedKey.public_key}
              />
            </div>
            <div className="field">
              <label htmlFor="gen-sec">Secret key (one-time view)</label>
              <div className="password-row">
                <input
                  id="gen-sec"
                  type="text"
                  readOnly
                  className="input input--mono"
                  value={generatedKey.secret_key}
                />
                <button
                  type="button"
                  className="btn"
                  onClick={() => {
                    void navigator.clipboard?.writeText(generatedKey.secret_key);
                    setKeyCopied(true);
                  }}
                >
                  {keyCopied ? 'Copied' : 'Copy'}
                </button>
              </div>
              <span className="field-hint measure">Stored at {generatedKey.key_path} (mode 0600)</span>
            </div>
          </div>
        ) : (
          <div className="stack-sm">
            <p style={{ fontSize: 'var(--text-sm)', color: 'var(--color-ink-2)' }}>
              Generates an X25519 age keypair at <code className="measure">{keyPath}</code> outside
              your sync vault repository.
            </p>
            {syncStatus?.key_exists ? (
              <label className="rim-check-label" htmlFor="gen-force">
                <input
                  id="gen-force"
                  type="checkbox"
                  className="rim-check"
                  checked={genKeyForce}
                  onChange={(e) => setGenKeyForce(e.target.checked)}
                />
                <span>Overwrite existing key file (old encrypted files need the previous key)</span>
              </label>
            ) : null}
          </div>
        )}
      </ModalDialog>

      <ModalDialog
        open={importKeyModalOpen}
        title="Import Existing age Private Key"
        onClose={() => setImportKeyModalOpen(false)}
        footer={
          <>
            <button type="button" className="btn" onClick={() => setImportKeyModalOpen(false)}>
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-primary"
              disabled={importingKey || !importKeyInput.trim()}
              aria-busy={importingKey}
              onClick={() => void handleImportKey()}
            >
              {importingKey ? 'Importing…' : 'Import key'}
            </button>
          </>
        }
      >
        <div className="stack-sm">
          <p className="field-hint">
            Paste your <code className="measure">AGE-SECRET-KEY-1...</code> string from another
            device to decrypt and sync this vault.
          </p>
          <div className="field">
            <label htmlFor="imp-age-secret">age secret identity</label>
            <textarea
              id="imp-age-secret"
              rows={3}
              className="input input--mono"
              spellCheck={false}
              placeholder="AGE-SECRET-KEY-1..."
              value={importKeyInput}
              onChange={(e) => setImportKeyInput(e.target.value)}
            />
          </div>
        </div>
      </ModalDialog>
    </>
  );
}

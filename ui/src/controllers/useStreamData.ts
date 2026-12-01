import { useCallback, useEffect, useRef, useState } from 'react';
import { api } from '../api';
import type { MemoryHit, RawEventView, SessionSummary } from '../types';
import {
  MEM_PAGE_SIZE,
  SESSIONS_PAGE_SIZE,
  TAIL_PAGE_SIZE,
  TICK_DEBOUNCE_MS,
  mergeOlderTail,
  type TailFilter,
} from './streamModel';

function takeOver(ref: { current: AbortController | null }): AbortController {
  ref.current?.abort();
  const ctl = new AbortController();
  ref.current = ctl;
  return ctl;
}

export interface UseStreamDataOptions {
  projectFilter: string;
  clientFilter: string;
  hideEmptySessions: boolean;
  tailFilter: TailFilter;
  railVisible: boolean;
  sseMemoryTick: number;
  sseSessionTick: number;
  sseTailTick: number;
}

export function useStreamData({
  projectFilter,
  clientFilter,
  hideEmptySessions,
  tailFilter,
  railVisible,
  sseMemoryTick,
  sseSessionTick,
  sseTailTick,
}: UseStreamDataOptions) {
  const [memHits, setMemHits] = useState<MemoryHit[]>([]);
  const [memTotal, setMemTotal] = useState(0);
  const [memLoading, setMemLoading] = useState(true);
  const [memError, setMemError] = useState<string | null>(null);

  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [sessionsTotal, setSessionsTotal] = useState(0);
  const [sessionsLoading, setSessionsLoading] = useState(true);
  const [sessionsError, setSessionsError] = useState<string | null>(null);

  const [rawEvents, setRawEvents] = useState<RawEventView[]>([]);
  const [tailNextCursor, setTailNextCursor] = useState<string | null>(null);
  const [tailTotal, setTailTotal] = useState(0);
  const [tailLoading, setTailLoading] = useState(true);
  const [tailLoadingMore, setTailLoadingMore] = useState(false);
  const [tailError, setTailError] = useState<string | null>(null);
  const [tailOlderLoaded, setTailOlderLoaded] = useState(false);

  const memFilterKey = `${projectFilter}:${clientFilter}`;
  const [memPageState, setMemPageState] = useState({ key: memFilterKey, page: 1 });
  const memPage = memPageState.key === memFilterKey ? memPageState.page : 1;
  const [memNewState, setMemNewState] = useState({ key: memFilterKey, value: false });
  const memHasNew = memNewState.key === memFilterKey && memNewState.value;

  const sessFilterKey = `${projectFilter}|${clientFilter}|${hideEmptySessions ? 'nonempty' : 'all'}`;
  const [sessPageState, setSessPageState] = useState({ key: sessFilterKey, page: 1 });
  const sessionsPage = sessPageState.key === sessFilterKey ? sessPageState.page : 1;
  const [sessNewState, setSessNewState] = useState({ key: sessFilterKey, value: false });
  const sessionsHasNew = sessNewState.key === sessFilterKey && sessNewState.value;

  const tailFilterKey = `${projectFilter}:${clientFilter}:${tailFilter}`;
  const [tailNewState, setTailNewState] = useState({ key: tailFilterKey, value: false });
  const tailHasNew = tailNewState.key === tailFilterKey && tailNewState.value;
  const [tailPausedState, setTailPausedState] = useState({ key: tailFilterKey, paused: false });
  const tailPaused = tailPausedState.key === tailFilterKey && tailPausedState.paused;

  const prevMemTickRef = useRef(sseMemoryTick);
  const prevSessTickRef = useRef(sseSessionTick);
  const prevTailTickRef = useRef(sseTailTick);
  const latestSessTickRef = useRef(sseSessionTick);
  const latestTailTickRef = useRef(sseTailTick);
  latestSessTickRef.current = sseSessionTick;
  latestTailTickRef.current = sseTailTick;
  const memAbortRef = useRef<AbortController | null>(null);
  const sessAbortRef = useRef<AbortController | null>(null);
  const tailAbortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    return () => {
      memAbortRef.current?.abort();
      sessAbortRef.current?.abort();
      tailAbortRef.current?.abort();
    };
  }, []);

  const setMemPage = useCallback(
    (page: number) => {
      setMemNewState({ key: memFilterKey, value: false });
      setMemPageState({ key: memFilterKey, page });
    },
    [memFilterKey],
  );

  const markMemNew = useCallback(() => {
    setMemNewState({ key: memFilterKey, value: true });
  }, [memFilterKey]);

  const setSessionsPage = useCallback(
    (page: number) => {
      setSessNewState({ key: sessFilterKey, value: false });
      setSessPageState({ key: sessFilterKey, page });
    },
    [sessFilterKey],
  );

  const toggleTailPaused = useCallback(() => {
    setTailPausedState((prev) => ({
      key: tailFilterKey,
      paused: !(prev.key === tailFilterKey && prev.paused),
    }));
  }, [tailFilterKey]);

  const loadMemories = useCallback(async () => {
    const ctl = takeOver(memAbortRef);
    setMemLoading(true);
    setMemError(null);
    try {
      const res = await api.searchMemories(
        {
          project_id: projectFilter || undefined,
          source_client: clientFilter || undefined,
          sort: 'recent',
          limit: MEM_PAGE_SIZE,
          offset: (memPage - 1) * MEM_PAGE_SIZE,
        },
        ctl.signal,
      );
      if (res.total > 0 && (memPage - 1) * MEM_PAGE_SIZE >= res.total) {
        setMemPageState({
          key: memFilterKey,
          page: Math.max(1, Math.ceil(res.total / MEM_PAGE_SIZE)),
        });
        return;
      }
      setMemHits(res.memories);
      setMemTotal(res.total);
    } catch (err) {
      if (ctl.signal.aborted) return;
      setMemError(err instanceof Error ? err.message : 'Failed to load memories');
    } finally {
      if (!ctl.signal.aborted) setMemLoading(false);
    }
  }, [projectFilter, clientFilter, memPage, memFilterKey]);

  const loadSessions = useCallback(async () => {
    const ctl = takeOver(sessAbortRef);
    prevSessTickRef.current = latestSessTickRef.current;
    setSessionsLoading(true);
    setSessionsError(null);
    try {
      const sRes = await api.sessions(
        {
          project_id: projectFilter || undefined,
          client: clientFilter || undefined,
          hide_empty: hideEmptySessions || undefined,
          limit: SESSIONS_PAGE_SIZE,
          offset: (sessionsPage - 1) * SESSIONS_PAGE_SIZE,
        },
        ctl.signal,
      );
      if (sRes.total > 0 && (sessionsPage - 1) * SESSIONS_PAGE_SIZE >= sRes.total) {
        setSessPageState({
          key: sessFilterKey,
          page: Math.max(1, Math.ceil(sRes.total / SESSIONS_PAGE_SIZE)),
        });
        return;
      }
      setSessions(sRes.sessions);
      setSessionsTotal(sRes.total);
    } catch (err) {
      if (ctl.signal.aborted) return;
      setSessionsError(err instanceof Error ? err.message : 'Failed to load sessions');
    } finally {
      if (!ctl.signal.aborted) setSessionsLoading(false);
    }
  }, [projectFilter, clientFilter, hideEmptySessions, sessionsPage, sessFilterKey]);

  const loadTail = useCallback(async () => {
    const ctl = takeOver(tailAbortRef);
    prevTailTickRef.current = latestTailTickRef.current;
    setTailLoading(true);
    setTailLoadingMore(false);
    setTailError(null);
    try {
      const rRes = await api.rawEvents(
        {
          project_id: projectFilter || undefined,
          client: clientFilter || undefined,
          kind: tailFilter,
          limit: TAIL_PAGE_SIZE,
        },
        ctl.signal,
      );
      setRawEvents(rRes.events);
      setTailNextCursor(rRes.next_cursor);
      setTailTotal(rRes.total);
      setTailOlderLoaded(false);
      setTailNewState({ key: tailFilterKey, value: false });
    } catch (err) {
      if (ctl.signal.aborted) return;
      setTailError(err instanceof Error ? err.message : 'Failed to load event tail');
    } finally {
      if (!ctl.signal.aborted) setTailLoading(false);
    }
  }, [projectFilter, clientFilter, tailFilter, tailFilterKey]);

  const loadOlderTail = useCallback(async () => {
    if (!tailNextCursor || tailLoadingMore) return;
    const ctl = takeOver(tailAbortRef);
    setTailLoadingMore(true);
    setTailError(null);
    try {
      const rRes = await api.rawEvents(
        {
          project_id: projectFilter || undefined,
          client: clientFilter || undefined,
          kind: tailFilter,
          limit: TAIL_PAGE_SIZE,
          before: tailNextCursor,
        },
        ctl.signal,
      );
      setRawEvents((prev) => mergeOlderTail(prev, rRes.events));
      setTailNextCursor(rRes.next_cursor);
      setTailTotal(rRes.total);
      setTailOlderLoaded(true);
    } catch (err) {
      if (ctl.signal.aborted) return;
      setTailError(err instanceof Error ? err.message : 'Failed to load older events');
    } finally {
      if (!ctl.signal.aborted) setTailLoadingMore(false);
    }
  }, [tailNextCursor, tailLoadingMore, projectFilter, clientFilter, tailFilter]);

  useEffect(() => {
    void loadMemories();
  }, [loadMemories]);

  useEffect(() => {
    if (!railVisible) return;
    void loadSessions();
  }, [railVisible, loadSessions]);

  useEffect(() => {
    if (!railVisible) return;
    void loadTail();
  }, [railVisible, loadTail]);

  useEffect(() => {
    if (sseMemoryTick === prevMemTickRef.current) return;
    prevMemTickRef.current = sseMemoryTick;
    if (memPage === 1) {
      const t = window.setTimeout(() => void loadMemories(), TICK_DEBOUNCE_MS);
      return () => window.clearTimeout(t);
    }
    setMemNewState({ key: memFilterKey, value: true });
  }, [sseMemoryTick, memPage, memFilterKey, loadMemories]);

  useEffect(() => {
    if (!railVisible) return;
    if (sseSessionTick === prevSessTickRef.current) return;
    prevSessTickRef.current = sseSessionTick;
    if (sessionsPage === 1) {
      const t = window.setTimeout(() => void loadSessions(), TICK_DEBOUNCE_MS);
      return () => window.clearTimeout(t);
    }
    setSessNewState({ key: sessFilterKey, value: true });
  }, [railVisible, sseSessionTick, sessionsPage, sessFilterKey, loadSessions]);

  useEffect(() => {
    if (!railVisible || tailPaused) return;
    if (sseTailTick === prevTailTickRef.current) return;
    if (tailOlderLoaded) {
      prevTailTickRef.current = sseTailTick;
      setTailNewState({ key: tailFilterKey, value: true });
      return;
    }
    // Mark the tick seen only when the fetch fires, so a Pause inside the window still catches up.
    const t = window.setTimeout(() => {
      prevTailTickRef.current = sseTailTick;
      void loadTail();
    }, TICK_DEBOUNCE_MS);
    return () => window.clearTimeout(t);
  }, [railVisible, sseTailTick, tailPaused, tailOlderLoaded, tailFilterKey, loadTail]);

  return {
    memHits,
    setMemHits,
    memTotal,
    memLoading,
    memError,
    memPage,
    memHasNew,
    setMemPage,
    markMemNew,
    loadMemories,
    sessions,
    sessionsTotal,
    sessionsLoading,
    sessionsError,
    sessionsPage,
    sessionsHasNew,
    setSessionsPage,
    loadSessions,
    rawEvents,
    tailNextCursor,
    tailTotal,
    tailLoading,
    tailLoadingMore,
    tailError,
    tailOlderLoaded,
    tailHasNew,
    tailPaused,
    toggleTailPaused,
    loadTail,
    loadOlderTail,
  };
}

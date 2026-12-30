import type {
  EngineInfo,
  Message,
  SessionMeta,
  Workspace,
  WorkspaceGroup,
} from "@/lib/ipc";
import { EMPTY_SESSION, type SessionState } from "./stream";
import { sessionKey, type ActiveSession } from "./persistence";
import type { ChatStore } from "./types";

// Live routing still uses engine/id. Never let catalog order decide which
// workspace an ambiguous sidebar action targets.
function scopedThreadId(key: string, workspace: string) {
  return JSON.stringify([key, workspace]);
}

export function catalogThreadId(index: ReadonlyMap<string, SessionMeta>, key: string, workspace: string) {
  return index.has(key) ? key : scopedThreadId(key, workspace);
}

const indexes = new WeakMap<SessionMeta[], {
  index: ReadonlyMap<string, SessionMeta>;
  collisions: ReadonlySet<string>;
}>();

function catalog(sessions: SessionMeta[]) {
  const cached = indexes.get(sessions);
  if (cached) return cached;
  const index = new Map<string, SessionMeta>();
  const collisions = new Set<string>();
  for (const row of sessions) {
    const key = sessionKey(row.engine, row.sessionId, row.workspacePath);
    const prior = index.get(key);
    if (prior && prior.workspacePath !== row.workspacePath) {
      collisions.add(key);
      index.delete(key);
      index.set(scopedThreadId(key, prior.workspacePath), prior);
    }
    index.set(collisions.has(key) ? scopedThreadId(key, row.workspacePath) : key, row);
  }
  const result = { index, collisions };
  indexes.set(sessions, result);
  return result;
}

export function sessionsByKey(sessions: SessionMeta[]): ReadonlyMap<string, SessionMeta> {
  return catalog(sessions).index;
}

export function catalogCollisionKeys(sessions: SessionMeta[]): ReadonlySet<string> {
  return catalog(sessions).collisions;
}

/** The event transport only supplies engine and ID. A run without a local
 * route must never guess between workspaces sharing that pair. */
export function ambiguousEventSource(s: ChatStore, key: string): boolean {
  const visible = catalog(s.sessions ?? []);
  const hidden = s.hiddenRemoteSessions?.length ? catalog(s.hiddenRemoteSessions) : undefined;
  const listed = visible.index.get(key);
  const preserved = hidden?.index.get(key);
  if (visible.collisions.has(key) || hidden?.collisions.has(key) || (listed && preserved)) return true;
  const row = listed ?? preserved;
  const source = s.bySession[key]?.historySource;
  return !!row && !!source && !matchesHistorySource(row, source);
}

/** Recovery and background work only have a live key. Match its recorded
 * source, including the path, even if another workspace sorts first. */
export function sessionForHistoryKey(s: ChatStore, key: string): SessionMeta | undefined {
  const source = s.bySession[key]?.historySource;
  if (!source && ambiguousEventSource(s, key)) return;
  for (const rows of [s.sessions, s.hiddenRemoteSessions]) {
    if (!rows?.length) continue;
    const index = sessionsByKey(rows);
    const row = index.get(source ? catalogThreadId(index, key, source.workspacePath) : key);
    if (row && (!source || matchesHistorySource(row, source))) return row;
  }
}

export function hasUnsentInput(s: ChatStore, key: string): boolean {
  return !!(s.drafts[key] || s.composerAttachments[key]?.images.length || s.bySession[key]?.queue.length);
}

/** Selection, reload and split drop share a single live key. The previous
 * owner must release it before another workspace can safely take it over. */
export function sourceConflict(s: ChatStore, key: string, source: SessionMeta) {
  if (source.remotePathConflict) return "chat.exportMarkdown.sourceError";
  const cached = s.bySession[key];
  const changed = cached && !matchesHistorySource(source, cached.historySource);
  if (changed && hasUnsentInput(s, key)) return "chat.sessionUnsentSourceChanged";
  if ((changed && (cached.streaming || s.streamingByKey[key])) ||
      s.openTabs.some(tab => tab.engine === source.engine && tab.sessionId === source.sessionId &&
        tab.workspacePath !== source.workspacePath)) {
    return "chat.exportMarkdown.sourceError";
  }
}

/** Sidebar workspace groups (工作区二级分类), ordered by sortOrder then name. */
export function sortedWorkspaceGroups(
  groups: WorkspaceGroup[],
): WorkspaceGroup[] {
  return groups.slice().sort((a, b) => {
    const diff =
      (a.sortOrder ?? Number.MAX_SAFE_INTEGER) -
      (b.sortOrder ?? Number.MAX_SAFE_INTEGER);
    return diff !== 0 ? diff : a.name.localeCompare(b.name);
  });
}

/** History lists hide sessions of CLIs the user disabled in settings. An
 * empty engines list means listEngines failed — keep sessions rather than
 * blanking the sidebar. */
export function visibleSessions(
  sessions: SessionMeta[],
  engines: EngineInfo[],
): SessionMeta[] {
  if (engines.length === 0) return sessions;
  const enabled = new Set<string>();
  for (const e of engines) {
    if (e.enabled) enabled.add(e.id);
  }
  return sessions.filter((s) => enabled.has(s.engine));
}

function sessionCatalogKey(
  session: Pick<SessionMeta, "engine" | "sessionId" | "workspacePath">,
): string {
  return `${session.engine}\0${session.sessionId}\0${session.workspacePath}`;
}

/** A temporarily unlisted remote tab retains its read route, never local fallback. */
export function historyRoute(
  state: Pick<ChatStore, "sessions" | "hiddenRemoteSessions">,
  engine: string, sessionId: string, workspacePath: string,
) {
  const matches = (row: SessionMeta) => row.engine === engine && row.sessionId === sessionId &&
    (!workspacePath || row.workspacePath === workspacePath);
  return state.sessions.find(matches) ?? state.hiddenRemoteSessions.find(matches);
}

/** A prompt may be typed or queued before a scan replaces the backing file.
 * Check the current route before clearing any text or attachments. */
export function composerSourceChanged(s: ChatStore, tab: ActiveSession): boolean {
  const { engine, sessionId, workspacePath } = tab;
  if (!sessionId) return false;
  const source = s.bySession[sessionKey(engine, sessionId, workspacePath)]?.historySource;
  const listed = historyRoute(s, engine, sessionId, workspacePath);
  if (listed) return !matchesHistorySource(listed, source);
  return !!source?.remote || (!!source && source.workspacePath !== workspacePath) ||
    s.sessions.some(row => row.engine === engine && row.sessionId === sessionId);
}

/** Verify whether a cached session's recorded source matches a catalog entry. */
export function matchesHistorySource(
  session: Pick<SessionMeta, "workspacePath" | "remote" | "remotePath" | "filePath" | "remotePathConflict">,
  source?: SessionState["historySource"],
): boolean {
  if (session.remotePathConflict) return false;
  if (!source) return !session.remote;
  return (
    source.workspacePath === session.workspacePath &&
    Boolean(source.remote) === Boolean(session.remote) &&
    (session.remote
      ? source.remotePath === session.remotePath
      : !source.filePath || source.filePath === session.filePath)
  );
}

/** Only the accepted catalog can update an existing binding. Keep strict
 * comparisons for callers holding old reads, exports or user input. */
export function scannedHistorySource(
  source: SessionState["historySource"],
  row: SessionMeta,
  rows: SessionMeta[],
  workspaces: Workspace[],
): SessionState["historySource"] {
  if (!source || row.remotePathConflict) return source;
  const sameWorkspace = source.workspacePath === row.workspacePath;
  if (source.remote) return source;
  if (row.remote) {
    if (!source.pendingWorkspaceId || !sameWorkspace ||
        !workspaces.some(w => w.path === row.workspacePath && w.id === source.pendingWorkspaceId)) {
      return source;
    }
  } else if (!row.filePath) {
    return source;
  } else if (!source.filePath) {
    // Blank local paths are placeholders. Pin the first actual file so
    // later replacements cannot continue matching an empty path.
    if (!sameWorkspace) return source;
  } else {
    // The local scanner replaces a Codex rollout with its exact compressed
    // sibling on close and expands it on resume (alternate_rollout in Rust).
    const compression = row.engine === "codex" && sameWorkspace && (
      (row.filePath.endsWith(".jsonl") && source.filePath === row.filePath + ".zst") ||
      (source.filePath.endsWith(".jsonl") && row.filePath === source.filePath + ".zst")
    );
    const reattributed = row.engine === "agy" && !sameWorkspace && source.filePath === row.filePath &&
      /^[a-z]:[\\/]/i.test(source.workspacePath) && /^[a-z]:[\\/]/i.test(row.workspacePath);
    if (!compression && !reattributed) return source;
  }
  // Never choose a candidate by list order when the native ID is ambiguous.
  if (rows.some(other => other !== row && other.engine === row.engine && other.sessionId === row.sessionId)) {
    return source;
  }
  return row;
}

/** Merge plugin-sourced external sessions under the local scan: local wins
 *  on the same engine/sessionId/workspacePath, rows outside registered
 *  workspaces are dropped (the sidebar groups by workspacePath). */
export function mergeExternalSessions(
  local: SessionMeta[],
  external: SessionMeta[],
  workspacePaths: Iterable<string>,
): SessionMeta[] {
  if (external.length === 0) return local;
  const known = new Set(workspacePaths);
  const seen = new Set(local.map(sessionCatalogKey));
  const extra = external.filter(
    (e) => known.has(e.workspacePath) && !seen.has(sessionCatalogKey(e)),
  );
  return extra.length === 0 ? local : [...local, ...extra];
}

/**
 * Keep locally-live sessions a refresh has not caught up to. A new session
 * is upserted optimistically the moment its id is announced, but the scanner
 * only lists it after the CLI flushes the file and a scan completes — a
 * refresh landing in between (window focus, another turn's rescan, the
 * remember-model `sessions_changed` that adopting the id itself triggers)
 * would otherwise wipe the sidebar row until the next manual sync.
 * Locally-live = the session has state in `bySession` (messages, streaming);
 * `deleteSession` removes that state, so deleted rows are never resurrected.
 * Rows the scan ingested always win over the optimistic copy.
 */
export function preserveUnscannedSessions(
  refreshed: SessionMeta[],
  current: SessionMeta[],
  bySession: Record<string, SessionState>,
): SessionMeta[] {
  if (current.length === 0) return refreshed;
  const scanned = new Set(refreshed.map(sessionCatalogKey));
  const missing = current.filter((s) => {
    if (scanned.has(sessionCatalogKey(s))) return false;
    const state = bySession[sessionKey(s.engine, s.sessionId, s.workspacePath)];
    if (!state) return false;
    // A new local index entry for this ID supersedes the old one. Keeping
    // both would let a stale tab send to a file now owned by another project.
    if (!s.remote && s.filePath && refreshed.some(row => !row.remote &&
      row.engine === s.engine && row.sessionId === s.sessionId)) return false;
    return matchesHistorySource(s, state.historySource);
  });
  return missing.length === 0 ? refreshed : [...refreshed, ...missing];
}

/** Append committed timeline rows, assigning seq after the session's last
 * row; `patch` carries any extra per-site session changes. */
export function appendCommittedRows(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  key: string,
  rows: Omit<Message, "seq">[],
  patch: Partial<SessionState> = {},
) {
  set((s) => {
    const prev = s.bySession[key] ?? EMPTY_SESSION;
    const lastSeq = prev.messages.length
      ? prev.messages[prev.messages.length - 1].seq
      : 0;
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...prev,
          ...patch,
          messages: [
            ...prev.messages,
            ...rows.map((row, i) => ({ ...row, seq: lastSeq + 1 + i })),
          ],
        },
      },
    };
  });
}

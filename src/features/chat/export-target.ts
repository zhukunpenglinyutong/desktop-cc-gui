import { getConversationModeState } from "@/features/plugins/conversation/state";
import { sessionKey, type ActiveSession } from "./store/persistence";
import { matchesHistorySource } from "./store/session-utils";
import type { SessionState } from "./store/stream";
import type { SessionMeta } from "@/lib/ipc";

export { matchesHistorySource };

type Target = Pick<SessionMeta, "engine" | "sessionId"> & { workspacePath?: string };

export interface ExportSnapshotLike {
  hasMessages?: boolean;
  messages?: readonly unknown[];
  streaming?: boolean;
  historySource?: SessionState["historySource"];
}

export interface ExportStoreSlice {
  sessions: SessionMeta[];
  bySession?: Record<string, ExportSnapshotLike | undefined>;
  streamingByKey?: Record<string, boolean | undefined>;
  active?: ActiveSession | null;
}

export type ExportTargetResolution =
  | { status: "ok"; session: SessionMeta; persisted: boolean; hasLiveContent: boolean }
  | { status: "empty"; session: SessionMeta }
  | { status: "invalid" };

export function exportCandidates(sessions: SessionMeta[], target: Target) {
  return sessions.filter((row) =>
    row.engine === target.engine && row.sessionId === target.sessionId &&
    (target.workspacePath === undefined || row.workspacePath === target.workspacePath),
  );
}

function isPersistedSession(session: SessionMeta): boolean {
  return Boolean(session.remote || session.filePath.trim());
}

function sameExportSource(listed: SessionMeta, requested: SessionMeta) {
  if (
    listed.engine !== requested.engine ||
    listed.sessionId !== requested.sessionId ||
    listed.workspacePath !== requested.workspacePath ||
    Boolean(listed.remote) !== Boolean(requested.remote)
  ) {
    return false;
  }
  if (listed.remote) return listed.remotePath === requested.remotePath;
  // An unpersisted local draft may flush to disk while the dialog is open.
  return !requested.filePath.trim() || listed.filePath === requested.filePath;
}

export function hasSessionIdCollision(session: Target, state: ExportStoreSlice): boolean {
  const siblings = exportCandidates(state.sessions, {
    engine: session.engine,
    sessionId: session.sessionId,
  });
  return (
    siblings.length > 1 ||
    Boolean(
      session.workspacePath !== undefined &&
      state.active?.engine === session.engine &&
      state.active.sessionId === session.sessionId &&
      state.active.workspacePath !== session.workspacePath,
    )
  );
}

function snapshotHasMessages(snapshot?: ExportSnapshotLike): boolean {
  if (!snapshot) return false;
  if (snapshot.messages) return snapshot.messages.length > 0;
  return Boolean(snapshot.hasMessages);
}

export function resolveExportSnapshot<T extends ExportSnapshotLike>(
  session: SessionMeta,
  state: Pick<ExportStoreSlice, "sessions" | "active"> & {
    bySession?: Record<string, T | undefined>;
  },
): T | undefined {
  if (hasSessionIdCollision(session, state)) return undefined;
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const snapshot = state.bySession?.[key];
  if (!snapshot || !matchesHistorySource(session, snapshot.historySource)) return undefined;
  return snapshot;
}

export function isExportTargetStreaming(
  session: SessionMeta,
  state: ExportStoreSlice,
): boolean {
  if (hasSessionIdCollision(session, state)) return false;
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const snapshot = state.bySession?.[key];
  if (snapshot) {
    if (!matchesHistorySource(session, snapshot.historySource)) return false;
    return Boolean(snapshot.streaming || state.streamingByKey?.[key]);
  }
  return !session.remote && Boolean(state.streamingByKey?.[key]);
}

export function hasExportContent(session: SessionMeta, live: boolean) {
  return Boolean(session.remote || session.messageCount > 0 || live);
}

/**
 * Single source of truth for verifying a concrete export target against the
 * live catalog and in-memory state. Persisted local and remote sessions must
 * uniquely match a catalog entry; missing-catalog fallback is limited to
 * unpersisted local sessions backed by a source-matched in-memory snapshot.
 */
export function resolveExportTarget(
  session: SessionMeta,
  state: ExportStoreSlice,
): ExportTargetResolution {
  if (!session.workspacePath.trim() || !session.sessionId) return { status: "invalid" };
  if (session.remote ? !session.remotePath?.trim() : Boolean(session.remotePath?.trim())) {
    return { status: "invalid" };
  }
  const snapshot = resolveExportSnapshot(session, state);
  const hasLiveContent = snapshotHasMessages(snapshot);
  const matches = exportCandidates(state.sessions, session);
  if (matches.length > 0) {
    if (matches.length !== 1 || !sameExportSource(matches[0], session)) {
      return { status: "invalid" };
    }
    const target = matches[0];
    if (!hasExportContent(target, hasLiveContent)) {
      return { status: "empty", session: target };
    }
    return {
      status: "ok",
      session: target,
      persisted: isPersistedSession(target),
      hasLiveContent,
    };
  }
  if (isPersistedSession(session)) return { status: "invalid" };
  if (
    state.sessions.some(
      (row) => row.engine === session.engine && row.sessionId === session.sessionId,
    ) ||
    !snapshot
  ) {
    return { status: "invalid" };
  }
  if (!hasLiveContent) return { status: "empty", session };
  return { status: "ok", session, persisted: false, hasLiveContent: true };
}

/**
 * Resolve an export target from an entry-point identity (`active`, tab session,
 * or sidebar thread id). Omitting `workspacePath` rejects any cross-workspace
 * ambiguity rather than guessing.
 */
export function resolveExportTargetByIdentity(
  target: Target,
  state: ExportStoreSlice,
): ExportTargetResolution {
  if (!target.sessionId) return { status: "invalid" };
  const matches = exportCandidates(state.sessions, target);
  if (matches.length > 1) return { status: "invalid" };
  if (matches.length === 1) return resolveExportTarget(matches[0], state);
  if (target.workspacePath === undefined || !target.workspacePath.trim()) {
    return { status: "invalid" };
  }
  const synthetic: SessionMeta = {
    engine: target.engine,
    sessionId: target.sessionId,
    workspacePath: target.workspacePath,
    filePath: "",
    fileSize: 0,
    fileMtimeMs: 0,
    title: "",
    preview: "",
    createdAt: null,
    updatedAt: null,
    messageCount: 1,
    pinned: false,
    customTitle: null,
  };
  return resolveExportTarget(synthetic, state);
}

export function validExportTarget(
  session: SessionMeta,
  stateOrSessions: ExportStoreSlice | SessionMeta[],
): boolean {
  const state: ExportStoreSlice = Array.isArray(stateOrSessions)
    ? { sessions: stateOrSessions }
    : stateOrSessions;
  return resolveExportTarget(session, state).status !== "invalid";
}

// The command can run after a mode change but before React commits the header.
export function canExportActiveSession(session: SessionMeta, active: ActiveSession | null) {
  const { engine, sessionId, workspacePath } = session;
  if (!active || active.engine !== engine || active.sessionId !== sessionId ||
      active.workspacePath !== workspacePath) return false;
  const modes = getConversationModeState();
  return !modes.isModeActive(sessionKey(engine, sessionId, workspacePath), workspacePath);
}

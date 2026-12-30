import { ipc, type SessionMeta } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { invalidateSlashCommandCatalog } from "@/components/application/ai-chat/slash-commands";
import { movePendingPlanReviews } from "./plan-review";
import { pendingWorkspaceOfKey, persistTabs, sessionKey } from "./persistence";
import { migrateSessionContributions } from "./session-contributions";
import { moveComposerState } from "./attachments";
import { migrateAutoCompactSettings } from "../auto-compact-context";
import { migratePendingStream, moveSessionFlag, routeRun, runRouting } from "./stream";
import type { ChatStore } from "../store";
import { dispatchSessionCreated } from "@/features/plugins/runtime/hooks";
import { workspaceMetadata } from "./lifecycle";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { sessionProvider, sessionSelection } from "./selection";
import { noteFirstBinding } from "./selection-persistence";
import { scannedHistorySource } from "./session-utils";
import { migrateSelectedBot } from "@/features/bots/selected-bot";
import type { ChatEngineEvent, EngineEventDeps } from "./engine-events";
import { runLifecycles, persistAcceptedFrames } from "./engine-lifecycle";
import { reapOrphanedRuns } from "./engine-terminal";
import { adoptPendingTab, adoptPendingTabs, matchesPendingTab, migrateSessionDraft, type NativeSession } from "./session-adoption";

/** Collapse whitespace and cap a prompt for use as a session title. */
export function firstLineTitle(text: string): string {
  return text.replace(/\s+/g, " ").trim().slice(0, 40);
}

/** List-cache entry for a session the backend scanner has not seen yet. */
export function optimisticMeta(
  engine: string,
  sessionId: string,
  workspacePath: string,
  title: string,
): SessionMeta {
  const now = Date.now();
  return {
    engine,
    sessionId,
    workspacePath,
    filePath: "",
    fileSize: 0,
    fileMtimeMs: 0,
    title,
    preview: "",
    createdAt: now,
    updatedAt: now,
    messageCount: 1,
    pinned: false,
    customTitle: null,
  };
}

/** Insert a freshly created session into the sidebar list cache (or bump its
 * timestamp when already present). Without this the row and the tab title
 * stayed missing/"新对话" until the post-turn rescan completed. */
export function upsertSessionMetaInto(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  meta: SessionMeta,
) {
  set((s) => {
    const key = sessionKey(meta.engine, meta.sessionId, meta.workspacePath);
    if (s.archivedSessionKeys[key]) {
      return {};
    }
    const idx = s.sessions.findIndex(
      (x) => x.engine === meta.engine && x.sessionId === meta.sessionId && x.workspacePath === meta.workspacePath,
    );
    if (idx < 0) {
      // A same-ID row elsewhere is not a placeholder for this workspace.
      if (s.sessions.some(row => row.engine === meta.engine && row.sessionId === meta.sessionId)) return {};
      return { sessions: [meta, ...s.sessions] };
    }
    const sessions = s.sessions.slice();
    sessions[idx] = { ...sessions[idx], updatedAt: meta.updatedAt };
    // The scan may have beaten the native ID announcement / launch reply.
    const current = s.bySession[key];
    if (current?.historySource?.pendingWorkspaceId) {
      const historySource = scannedHistorySource(current.historySource, sessions[idx], sessions, s.workspaces);
      if (historySource !== current.historySource) {
        return { sessions, bySession: { ...s.bySession, [key]: { ...current, historySource } } };
      }
    }
    return { sessions };
  });
}

function resolveAnnouncement(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
  nativeId: string,
) {
  const lifecycle = runLifecycles.get(event.runId);
  if (lifecycle) {
    lifecycle.sessionId = nativeId;
    persistAcceptedFrames(lifecycle);
  }
  // Resolve the workspace from the tab that owns this key — not from the
  // active tab. A first message sent on a background tab must not adopt the
  // foreground tab's workspace (the session would be orphaned there).
  const state = deps.get();
  const owner = state.openTabs.find(
    (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
  );
  // A plugin run has no tab. Its pending route still carries the
  // workspace, even if the foreground has a draft for the same engine.
  const routedWorkspace = pendingWorkspaceOfKey(event.engine, key);
  const workspacePath =
    lifecycle?.workspace.path ||
    owner?.workspacePath ||
    routedWorkspace ||
    state.bySession[key]?.historySource?.workspacePath ||
    state.sessions?.find(meta => meta.engine === event.engine && meta.sessionId === nativeId)?.workspacePath ||
    state.active?.workspacePath ||
    "";
  const newKey = sessionKey(event.engine, nativeId, workspacePath);
  const pendingKey = sessionKey(event.engine, null, workspacePath);
  // A resumed engine can announce the same id on every turn. Only the
  // actual pending route owns the draft, composer, bot and compact settings.
  const routedSession = state.bySession[key];
  const runOwnedKey = lifecycle && routedSession?.pendingRunId !== lifecycle.turnId
    ? Object.keys(state.bySession).find(
        (candidate) => state.bySession[candidate]?.pendingRunId === lifecycle.turnId,
      )
    : undefined;
  const fromKey = runOwnedKey ?? (
    pendingKey !== newKey && runRouting.get(event.runId) === pendingKey
      ? pendingKey
      : key
  );

  const launchId = state.bySession[fromKey]?.pendingRunId;
  const ownsPendingTab = fromKey === pendingKey &&
    (!launchId || state.openTabs.some((t) => t.launchId === launchId &&
      sessionKey(t.engine, t.sessionId, t.workspacePath) === pendingKey));
  const ownsPending = ownsPendingTab;
  const activeAdoptsPending = ownsPending && matchesPendingTab(state.active, event.engine, workspacePath) &&
    (!launchId || state.active.launchId === launchId);
  const native: NativeSession = { engine: event.engine, sessionId: nativeId, workspacePath };
  return { native, newKey, fromKey, ownsPending, launchId, activeAdoptsPending, workspace: lifecycle?.workspace };
}

type Announcement = ReturnType<typeof resolveAnnouncement>;

function migrateTranscript(
  { native, fromKey, newKey, ownsPending, launchId }: Announcement,
  deps: EngineEventDeps,
  identityOnly: boolean,
  runId: string,
) {
  const { engine, sessionId: nativeId, workspacePath } = native;
  // Unflushed stream chunks sit under the pre-migration key; move them too.
  migratePendingStream(fromKey, newKey);
  if (ownsPending) {
    // A delta-only engine reports no native id from the send, so a remembered
    // session contribution still sits under the pending scope. Rekey it onto the
    // native id exactly like the session state (the workspace resolved above is
    // the one sendPrompt remembered under), so later turns re-inject it.
    deps.set((s) => {
      const next = migrateSessionContributions(
        s.sessionContributions,
        engine,
        workspacePath,
        nativeId,
      );
      return next ? { sessionContributions: next } : {};
    });
  }
  // Migrate pending key -> native key.
  deps.set((s) => {
    const prev = s.bySession[fromKey];
    if (!prev) return {};
    const cur = s.bySession[newKey];
    const messages =
      cur && cur !== prev && cur.messages.length > 0
        ? [...prev.messages, ...cur.messages]
        : prev.messages;
    // prev (the sender's live turn under the pending key) owns the scalar
    // fields: queue, turnStartedAt, streaming and the active model/effort/
    // provider stamps. cur is a placeholder built from EMPTY_SESSION by
    // events that beat this session event to the native key — spreading it
    // last would silently drop a queue the user filled mid-flight. cur keeps
    // only what arrived under the native key: usage tails and settle records.
    const bySession = {
      ...s.bySession,
      [newKey]: {
        ...cur,
        ...prev,
        pendingRunId: undefined,
        activeRunId: identityOnly ? undefined : prev.activeRunId ?? runId,
        messages,
        usage: cur?.usage ?? prev.usage,
        turnUsage: cur?.turnUsage ?? prev.turnUsage,
        settledRunIds: [
          ...new Set([
            ...(prev.settledRunIds ?? []),
            ...(cur && cur !== prev ? (cur.settledRunIds ?? []) : []),
          ]),
        ],
      },
    };
    if (fromKey !== newKey) delete bySession[fromKey];
    const ownsComposer = ownsPending || fromKey.startsWith("launch:");
    const drafts = ownsComposer ? migrateSessionDraft(s.drafts, fromKey, newKey) : s.drafts;
    // Pending attachments follow their tab the same way the draft does: the
    // composer reads the native key afterwards, so chips left under `new:`
    // would vanish from the very conversation that sent them. The recorded
    // move also redirects a picture that is still being saved.
    const attachments = ownsComposer ? moveComposerState(s, fromKey, newKey) : {};
    const streamingByKey = moveSessionFlag(s.streamingByKey, fromKey, newKey);
    const retryingByKey = moveSessionFlag(s.retryingByKey, fromKey, newKey);
    const activeNext = ownsPending && matchesPendingTab(s.active, engine, workspacePath) && (!launchId || s.active.launchId === launchId)
      ? adoptPendingTab(s.active, native, "event")
      : s.active;
    return {
      bySession,
      drafts,
      ...attachments,
      pendingPlanReviewsByKey: movePendingPlanReviews(s.pendingPlanReviewsByKey, fromKey, newKey),
      streamingByKey,
      retryingByKey,
      active: activeNext,
    };
  });
}

function adoptSessionTabs(
  { native, activeAdoptsPending, launchId }: Announcement,
  deps: EngineEventDeps,
) {
  const { engine, sessionId: nativeId, workspacePath } = native;
  deps.set((s) => {
    const openTabs = adoptPendingTabs(s.openTabs, native, "event", launchId);
    persistTabs(openTabs, s.active);
    return { openTabs };
  });
  if (activeAdoptsPending && deps.get().active?.sessionId === nativeId) {
    emitSessionActivated(
      engine,
      nativeId,
      sessionSelection(deps.get(), engine, nativeId, workspacePath),
    );
  }
}

function publishSession(
  { native, newKey, fromKey, ownsPending, workspace: knownWorkspace }: Announcement,
  deps: EngineEventDeps,
) {
  const { engine, sessionId: nativeId, workspacePath } = native;
  if (!deps.get().createdSessionKeys[newKey]) {
    deps.set((s) => ({
      createdSessionKeys: { ...s.createdSessionKeys, [newKey]: true },
    }));
    // One workspace, one identity: fall back to the same metadata helper every
    // other hook event uses — fabricating id = path would hand plugins a
    // second identity for the same directory.
    // Test doubles and early boot states may lack the workspaces list; the
    // helper derives a stable id from the path either way.
    const workspace =
      knownWorkspace ?? workspaceMetadata(deps.get().workspaces ?? [], workspacePath);
    dispatchSessionCreated({
      engine,
      sessionId: nativeId,
      workspace,
      occurredAt: new Date().toISOString(),
    });
  }
  if (ownsPending) {
    migrateSelectedBot(workspacePath, nativeId);
    migrateAutoCompactSettings(fromKey, newKey);
  }
  // Sidebar row + tab title pick the new session up immediately instead of
  // waiting for the post-turn rescan.
  const firstUser = (deps.get().bySession[newKey]?.messages ?? []).find(
    (m) => m.role === "user",
  );
  deps.upsertSessionMeta(
    optimisticMeta(
      engine,
      nativeId,
      workspacePath,
      firstUser ? firstLineTitle(firstUser.text) : "",
    ),
  );
}

export function onSession(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
  identityOnly = false,
) {
  const nativeId = event.data as string;
  // Init can arrive after this event: SessionStart hooks emit
  // `system/hook_started` (with a session_id) before `system/init`, and the
  // backend records the advertised command list only when init is parsed.
  // This is a best-effort refresh; `onDone` invalidates again once the first
  // turn settles, so a catalog fetched during the hook window is not cached
  // for its full TTL.
  if (event.engine === "claude") invalidateSlashCommandCatalog();
  const announcement = resolveAnnouncement(event, key, deps, nativeId);
  const { fromKey, newKey, launchId } = announcement;
  const state = deps.get();
  const launch = launchId && fromKey !== newKey ? state.bySession[fromKey] : undefined;
  const sentModel = launch?.requestedModel ?? null;
  if (launch?.activeProvider) {
    // A different client may already have bound this id. Its model and
    // channel must win together, including when the launch used a default.
    const provider = launch.activeProvider;
    void (async () => {
      let inserted: boolean;
      try {
        inserted = await ipc.bindSessionProviderIfAbsent(event.engine, nativeId, provider, sentModel);
      } catch (error) {
        // A failed write invalidates local confirmation. Only a false
        // receipt establishes that there is a winner to refresh.
        noteFirstBinding(newKey, provider, false);
        throw error;
      }
      if (!inserted) {
        noteFirstBinding(newKey, provider, false);
        await deps.get().refreshSessions();
        return;
      }
      const current = deps.get();
      const tab = current.openTabs.find(t => t.engine === event.engine && t.sessionId === nativeId &&
        t.workspacePath === announcement.native.workspacePath && t.launchId === launchId);
      const listed = current.sessions.some(meta => meta.engine === event.engine && meta.sessionId === nativeId &&
        meta.workspacePath === announcement.native.workspacePath && meta.provider != null);
      if (tab && !listed && !current.archivedSessionKeys[newKey] && sessionProvider(current, tab) === provider) {
        noteFirstBinding(newKey, provider, true);
      }
    })().catch(error => deps.set(() => ({ actionError: errorText(error) })));
  } else if (sentModel) {
    void ipc
      .rememberSessionModel?.(event.engine, nativeId, sentModel)
      ?.catch(() => {});
  }
  const sentEffort = launch?.activeEffort;
  if (sentEffort) {
    void ipc
      .rememberSessionEffort?.(event.engine, nativeId, sentEffort)
      ?.catch(() => {});
  }
  if (!identityOnly || runRouting.has(event.runId)) {
    void reapOrphanedRuns(deps.set, routeRun(event.runId, announcement.newKey));
  }
  if (fromKey !== newKey) migrateTranscript(announcement, deps, identityOnly, event.runId);
  if (announcement.ownsPending) adoptSessionTabs(announcement, deps);
  publishSession(announcement, deps);
}

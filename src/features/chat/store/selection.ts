/**
 * Session selection for plugin events: the channel a session runs with and
 * the model selector the picker spells. Facts only — deriving a provider id
 * from a `provider/model` selector stays with the plugin, which knows its
 * engine's selector convention.
 */

import {
  emitSessionSelectionChanged,
  type SessionSelection,
} from "@/features/plugins/runtime/events";
import { isOfficialProvider, PSEUDO_LOCAL } from "@/features/settings/providers";
import { sameTab, sessionKey, type ActiveSession } from "./persistence";
import {
  resolveLaunchModel,
  resolveSessionProvider,
  type SessionState,
} from "./stream";

/** The slice of the chat store the resolver reads. */
export interface SelectionState {
  active: ActiveSession | null;
  openTabs: ActiveSession[];
  bySession: Record<
    string,
    Pick<SessionState, "activeProvider" | "activeModel" | "messages" | "requestedModel">
  >;
  providers: Record<string, string>;
  models: Record<string, string>;
  workspaceModels?: Record<string, Record<string, string>>;
  /** Remote workspaces use their own CLI configuration unless a tab or
   *  session explicitly binds a channel. Never inherit the desktop default. */
  workspaces?: { path: string; meta?: { wsl?: unknown } | null }[];
  /** Session rows: the only place that remembers a session's last model
   *  before its history has loaded. */
  sessions: { engine: string; sessionId: string; workspacePath?: string; remote?: boolean; model?: string | null; provider?: string | null }[];
}

export function isRemoteWorkspace(state: Pick<SelectionState, "workspaces" | "sessions">, path: string): boolean {
  return state.workspaces?.some((workspace) => workspace.path === path && workspace.meta?.wsl != null) === true ||
    state.sessions.some((session) => session.workspacePath === path && session.remote === true);
}

export function selectionDefaultModel(state: SelectionState, tab: ActiveSession, provider = sessionProvider(state, tab)): string | undefined {
  if (isRemoteWorkspace(state, tab.workspacePath)) {
    return provider == null ? state.workspaceModels?.[tab.workspacePath]?.[tab.engine] : undefined;
  }
  return usesEngineDefaultProvider(state, tab.engine, provider) ? state.models[tab.engine] : undefined;
}

export function sessionLaunchModel(state: SelectionState, tab: ActiveSession): string | undefined {
  const session = state.bySession[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)];
  const own = resolveLaunchModel(tab, session);
  if (own !== undefined) return own;
  const saved = tab.sessionId ? state.sessions.find((meta) =>
    meta.engine === tab.engine && meta.sessionId === tab.sessionId)?.model : undefined;
  return saved ?? selectionDefaultModel(state, tab);
}

/** Preserve a bound id even if it is missing from the current config. The
 *  launch path reports the failed lookup so the user can choose a channel. */
export function sessionProvider(
  state: Pick<SelectionState, "bySession" | "providers" | "sessions" | "workspaces">,
  tab: ActiveSession,
): string | undefined {
  const { engine, sessionId, workspacePath } = tab;
  const session = state.bySession[sessionKey(engine, sessionId, workspacePath)];
  const provider = resolveSessionProvider(tab, session);
  if (provider !== undefined) return provider;
  const meta = sessionId
    ? state.sessions.find((item) => item.engine === engine && item.sessionId === sessionId)
    : undefined;
  if (meta?.provider !== undefined && meta.provider !== null) return meta.provider;
  const remoteWorkspace = isRemoteWorkspace(state, workspacePath);
  return remoteWorkspace ? undefined : state.providers[engine];
}

export function usesEngineDefaultProvider(
  state: Pick<SelectionState, "providers">,
  engine: string,
  provider?: string | null,
): boolean {
  const normalize = (id?: string | null) => isOfficialProvider(id ?? "") ? PSEUDO_LOCAL : id;
  return normalize(provider) === normalize(state.providers[engine]);
}

/**
 * Resolve what `engine`/`sessionId` runs right now — the same precedence the
 * composer menus show (tab pick → saved request → workspace/engine default).
 *
 * `provider` is the selected channel id; the pseudo "use the engine's own
 * settings" marker is reported as null so plugins never have to know host
 * sentinels. `model` is the picker's selector (may include a `provider/`
 * prefix, e.g. `deepseek/deepseek-flash`) or null for the CLI default.
 */
export function sessionSelection(
  state: SelectionState,
  engine: string,
  sessionId: string | null,
  workspacePath: string,
): SessionSelection {
  // `active` first: a session event adopting the pending tab moves `active`
  // and `openTabs` in two separate sets, and the watcher below runs between
  // them — the stale tab-strip entry must not read as a model change.
  const tab =
    state.active && sameTab(state.active, engine, sessionId, workspacePath)
      ? state.active
      : state.openTabs.find((item) =>
          sameTab(item, engine, sessionId, workspacePath),
        );
  const target = tab ?? { engine, sessionId, workspacePath };
  const channel = sessionProvider(state, target);
  const model = sessionLaunchModel(state, target);
  return {
    provider: channel && !isOfficialProvider(channel) ? channel : null,
    model: model || null,
  };
}

/**
 * Keep plugins in step with what the active session runs: any store change
 * that moves its provider or model emits `session://selection-changed` once,
 * whichever path made it — the composer pickers, a channel edit in Settings
 * (refreshEngines), history that reveals the model, a pick made in another
 * window (refreshSessions). Engine response aliases do not change the selection.
 *
 * Moving to another session is not a change here: activateTab, selectSession,
 * startNewChat and the native-id adoption announce it with
 * `session://activated`. Returns the unsubscribe.
 */
export function watchSessionSelection(
  subscribe: (listener: (state: SelectionState) => void) => () => void,
): () => void {
  let last: { key: string; selection: SessionSelection } | null = null;
  let inputs: readonly unknown[] = [];
  return subscribe((state) => {
    const active = state.active;
    if (!active) {
      last = null;
      inputs = [];
      return;
    }
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const session = state.bySession[key];
    // The session's fields, not its record: usage and status patches swap
    // the record without touching the selection, and resolving would walk
    // the history again. Most other writes (other sessions' stream flushes,
    // drafts, unseen marks) touch none of the inputs.
    const next = [
      active,
      state.openTabs,
      session?.activeProvider,
      session?.activeModel,
      session?.requestedModel,
      session?.messages,
      state.providers,
      state.models,
      state.sessions,
      state.workspaces,
      state.workspaceModels,
    ];
    if (next.every((value, i) => value === inputs[i])) return;
    inputs = next;
    const selection = sessionSelection(
      state,
      active.engine,
      active.sessionId,
      active.workspacePath,
    );
    const previous = last;
    last = { key, selection };
    if (
      previous?.key !== key ||
      (previous.selection.provider === selection.provider &&
        previous.selection.model === selection.model)
    ) {
      return;
    }
    emitSessionSelectionChanged(active.engine, active.sessionId, selection);
  });
}

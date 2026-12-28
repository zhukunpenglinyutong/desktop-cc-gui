import { rememberCodexPermission } from "./permissions";
import { rememberSelection, type LaunchSelection } from "./selection-persistence";
import { dedupeTabs, type ActiveSession } from "./persistence";
import type { ChatStore } from "./types";

/** Only the pending row for this engine and workspace may receive the id. */
export function matchesPendingTab(
  tab: ActiveSession | null,
  engine: string,
  workspacePath: string,
): tab is ActiveSession & { sessionId: null } {
  return tab?.engine === engine && tab.sessionId === null && tab.workspacePath === workspacePath;
}

export interface NativeSession {
  engine: string;
  workspacePath: string;
  sessionId: string;
}

export function adoptPendingTab(
  tab: ActiveSession,
  native: NativeSession,
  source: "acknowledgement" | "event",
): ActiveSession {
  // An engine announcement clears the provider override. The launch
  // acknowledgement still carries the pending tab's explicit choice.
  return {
    ...tab,
    sessionId: native.sessionId,
    effort: undefined,
    ...(source === "event" ? { provider: undefined } : {}),
  };
}

export function adoptPendingTabs(
  tabs: ActiveSession[],
  native: NativeSession,
  source: "acknowledgement" | "event",
): ActiveSession[] {
  // Stamping more than one matching tab would create duplicate React keys.
  const index = tabs.findIndex((tab) => matchesPendingTab(tab, native.engine, native.workspacePath));
  return dedupeTabs(tabs.map((tab, i) => i === index ? adoptPendingTab(tab, native, source) : tab));
}

export function migrateSessionDraft(
  drafts: ChatStore["drafts"],
  fromKey: string,
  newKey: string,
): ChatStore["drafts"] {
  // A resumed engine may announce the same id. Never lose its draft or
  // overwrite an already-typed native draft with the pending one.
  const next = { ...drafts };
  if (newKey !== fromKey && next[fromKey] !== undefined) {
    if (next[newKey] === undefined) next[newKey] = next[fromKey];
    delete next[fromKey];
  }
  return next;
}

export function rememberDraftSelection(
  state: ChatStore,
  key: string,
  native: NativeSession,
  selection: LaunchSelection,
) {
  const { engine, sessionId, workspacePath } = native;
  const pending = state.bySession[key];
  const draft = key.startsWith("plugin:") ? undefined :
    state.openTabs.find(tab => matchesPendingTab(tab, engine, workspacePath)) ?? pending?.closedDraft;
  if (draft?.permission) rememberCodexPermission({ ...native, permission: draft.permission });
  const provider = draft?.provider ?? pending?.activeProvider ?? selection.provider;
  rememberSelection(engine, sessionId, {
    model: selection.model,
    effort: pending?.nextEffort ?? selection.effort,
    provider,
  });
  return provider;
}

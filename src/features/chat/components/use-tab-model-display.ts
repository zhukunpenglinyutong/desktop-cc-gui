import { useMemo } from "react";
import { EFFORT_LEVELS, type EffortLevel } from "@/components/application/ai-chat/effort-levels";
import { useChatStore, type ActiveSession } from "../store";
import { memoizeMessageHistory } from "./memoize-message-history";
import { isRemoteWorkspace, sessionLaunchModel, sessionProvider, sessionSelection } from "../store/selection";

/** Session records and history rows carry plain strings; anything that is not
 *  one of the picker's stops (a hand-edited settings file, an engine that
 *  reports its own vocabulary) is ignored instead of shown as a level. */
function asEffortLevel(value: string | null | undefined): EffortLevel | undefined {
  return value && (EFFORT_LEVELS as readonly string[]).includes(value)
    ? (value as EffortLevel)
    : undefined;
}

/** Display and request model, effort, and channel for the active tab.
 *
 * Display keeps the session's remembered model when there is no request
 * selector. The picker separately follows the request selector and default,
 * so response-side history can never become the next model sent to an engine.
 * Two omp sessions in one project therefore show their own models and do
 * not change under each other when the user switches tabs.
 *
 * Subscribed to scalar results so stream flushes do not re-render the
 * composer. Context usage separately follows the model that produced the
 * transcript, while the picker follows the next request's selector. */
export function useTabModelDisplay({
  active,
  activeEngine,
  sessionKey,
  models,
  efforts,
  providers,
}: {
  active: ActiveSession | null;
  activeEngine: string;
  sessionKey: string;
  models: Record<string, string>;
  efforts: Record<string, EffortLevel>;
  providers: Record<string, string>;
}) {
  const tabProvider = useChatStore((s) =>
    active?.engine === activeEngine ? sessionProvider(s, active) : undefined,
  );
  const tabModel = useChatStore((s) => active?.engine === activeEngine
    ? sessionSelection(s, activeEngine, active.sessionId, active.workspacePath).model ?? ""
    : undefined);
  const requestModel = useChatStore((s) => active?.engine === activeEngine
    ? sessionLaunchModel(s, active) ?? ""
    : undefined);
  const explicitRequestModel = useChatStore((s) => sessionKey
    ? s.bySession[sessionKey]?.requestedModel || ""
    : "");
  const workspaceModels = useChatStore((s) => active && isRemoteWorkspace(s, active.workspacePath)
    ? s.workspaceModels?.[active.workspacePath] : undefined);
  const remoteWorkspace = useChatStore((s) => active ? isRemoteWorkspace(s, active.workspacePath) : false);
  const sessionActiveEffort = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.activeEffort ?? null) : null,
  );
  const historyEffort = useMemo(() => memoizeMessageHistory((messages) => {
    for (let i = messages.length - 1; i >= 0; i--) {
      const effort = messages[i].effort;
      if (effort) return effort;
    }
    return null;
  }), []);
  const sessionHistoryEffort = useChatStore((s) =>
    sessionKey ? historyEffort(s.bySession[sessionKey]?.messages) : null,
  );
  const historyModel = useMemo(() => memoizeMessageHistory((messages) => {
    for (let i = messages.length - 1; i >= 0; i--) {
      const model = messages[i].model;
      if (model) return model;
    }
    return null;
  }), []);
  const sessionHistoryModel = useChatStore((s) =>
    sessionKey ? historyModel(s.bySession[sessionKey]?.messages) : null,
  );
  const sessionActiveModel = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.activeModel ?? null) : null,
  );
  // Context usage belongs to the model that produced the transcript.
  const contextModel = sessionActiveModel || sessionHistoryModel || requestModel ||
    (remoteWorkspace ? workspaceModels?.[activeEngine] : models[activeEngine]);
  const tabEffort = useMemo(() => {
    if (!active || active.engine !== activeEngine) return undefined;
    return (
      (active.sessionId === null ? active.effort : undefined) ||
      asEffortLevel(sessionActiveEffort) ||
      asEffortLevel(sessionHistoryEffort) ||
      efforts[activeEngine]
    );
  }, [
    active,
    activeEngine,
    sessionActiveEffort,
    sessionHistoryEffort,
    efforts,
  ]);
  const displayModels = useMemo(() => {
    if (tabModel === undefined) return models;
    const defaultModel = remoteWorkspace ? workspaceModels?.[activeEngine] : models[activeEngine];
    const rememberedModel = active && active.sessionId !== null
      ? (explicitRequestModel || active.model || sessionActiveModel || sessionHistoryModel || tabModel || defaultModel || "")
      : tabModel;
    return { ...(remoteWorkspace ? workspaceModels : models), [activeEngine]: rememberedModel };
  }, [tabModel, models, activeEngine, active, remoteWorkspace, workspaceModels, explicitRequestModel, sessionActiveModel, sessionHistoryModel]);
  const displayEfforts = useMemo(
    () =>
      tabEffort !== undefined
        ? { ...efforts, [activeEngine]: tabEffort }
        : efforts,
    [tabEffort, efforts, activeEngine],
  );
  const displayProviders = useMemo(
    () =>
      (tabProvider !== undefined || remoteWorkspace)
        ? { ...(remoteWorkspace ? {} : providers), [activeEngine]: tabProvider ?? "" }
        : providers,
    [tabProvider, providers, activeEngine, remoteWorkspace],
  );
  const requestModels = useMemo(
    () => requestModel !== undefined ? { ...(remoteWorkspace ? workspaceModels : models), [activeEngine]: requestModel } : models,
    [requestModel, remoteWorkspace, workspaceModels, models, activeEngine],
  );
  return { displayModels, requestModels, displayEfforts, displayProviders, contextModel };
}

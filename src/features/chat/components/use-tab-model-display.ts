import { useMemo } from "react";
import { EFFORT_LEVELS, type EffortLevel } from "@/components/application/ai-chat/effort-levels";
import { useChatStore, type ActiveSession } from "../store";
import { resolveLaunchModel } from "../store/stream";
import { memoizeMessageHistory } from "./memoize-message-history";

/** Session records and history rows carry plain strings; anything that is not
 *  one of the picker's stops (a hand-edited settings file, an engine that
 *  reports its own vocabulary) is ignored instead of shown as a level. */
function asEffortLevel(value: string | null | undefined): EffortLevel | undefined {
  if (value === "persistent") return value;
  return value && (EFFORT_LEVELS as readonly string[]).includes(value)
    ? (value as EffortLevel)
    : undefined;
}

/** Model/effort/channel the composer menus show for the active tab.
 *
 * The model picker shows the next request's selector. The response-side
 * model stays on the message and in the response check. Subscribe to scalar
 * results so stream flushes do not re-render the composer. */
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
  const tabModel = useChatStore((s) =>
    active?.engine === activeEngine
      ? resolveLaunchModel(active, s.bySession[sessionKey], models[activeEngine])
      : undefined,
  );
  // Keep the context gauge's observed window attached to the model that
  // produced the transcript, even if the next request will use a different one.
  const historyModel = useMemo(() => memoizeMessageHistory((messages) => {
    for (let i = messages.length - 1; i >= 0; i--) {
      const model = messages[i].model;
      if (model) return model;
    }
    return null;
  }), []);
  const contextModel = useChatStore((s) => {
    const session = s.bySession[sessionKey];
    return session?.activeModel || historyModel(session?.messages) || tabModel || models[activeEngine];
  });
  const sessionActiveEffort = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.nextEffort ?? s.bySession[sessionKey]?.activeEffort ?? null) : null,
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
  const displayModels = useMemo(
    () =>
      tabModel !== undefined ? { ...models, [activeEngine]: tabModel } : models,
    [tabModel, models, activeEngine],
  );
  const displayEfforts = useMemo(
    () =>
      tabEffort !== undefined
        ? { ...efforts, [activeEngine]: tabEffort }
        : efforts,
    [tabEffort, efforts, activeEngine],
  );
  // Channel has no transcript scan: native files never record it. Tab
  // override only on a pending new-chat (same as effort).
  const sessionActiveProvider = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.activeProvider ?? null) : null,
  );
  const tabProvider = useMemo(() => {
    if (!active || active.engine !== activeEngine) return undefined;
    return (
      (active.sessionId === null ? active.provider : undefined) ||
      sessionActiveProvider ||
      providers[activeEngine]
    );
  }, [active, activeEngine, sessionActiveProvider, providers]);
  const displayProviders = useMemo(
    () =>
      tabProvider !== undefined
        ? { ...providers, [activeEngine]: tabProvider }
        : providers,
    [tabProvider, providers, activeEngine],
  );
  return { displayModels, displayEfforts, displayProviders, contextModel };
}

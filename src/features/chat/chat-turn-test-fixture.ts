import { vi } from "vitest";
import { useChatStore, type ChatStore } from "./store";
import type { EngineEventDeps } from "./store/engine-events";
import { runRouting } from "./store/stream";

/** Direct delivery through the real store, with listener-side effects isolated. */
export function deps(refreshSessionUsage?: EngineEventDeps["refreshSessionUsage"]): EngineEventDeps {
  return {
    set: useChatStore.setState,
    get: useChatStore.getState,
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
    ...(refreshSessionUsage && { refreshSessionUsage }),
  };
}

/** Start with no tabs or routed run. Leave unrelated store slices untouched. */
export function resetTurn(overrides: Partial<ChatStore>) {
  localStorage.clear();
  vi.clearAllMocks();
  runRouting.clear();
  useChatStore.setState({
    openTabs: [],
    active: null,
    unseen: {},
    bySession: {},
    streamingByKey: {},
    ...overrides,
  });
}

export function resetDraft(activeEngine: string, overrides: Partial<ChatStore> = {}) {
  resetTurn({ activeEngine, models: {}, efforts: {}, drafts: {}, ...overrides });
}

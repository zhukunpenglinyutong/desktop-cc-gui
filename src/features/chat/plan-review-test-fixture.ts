import { vi } from "vitest";
import { type Message, type PlanRespondOutcome, type PlanReview } from "@/lib/ipc";
import { useChatStore } from "./store";
import { type ChatEngineEvent, type EngineEventDeps } from "./store/engine-events";
import { sessionKey } from "./store/persistence";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    respondPlanReview: vi.fn(async (): Promise<PlanRespondOutcome> => ({
      outcome: "applied",
      review: recordOf({ status: "approved", execution: "starting" }),
    })),
    listPlanReviews: vi.fn(async () => []),
    rescanSessions: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

export const KEY = sessionKey("claude", "s-1", "/tmp/ws");
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
export const ACTIVE = { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" };

export function recordOf(over: Partial<PlanReview> = {}): PlanReview {
  return {
    planId: "p-1",
    engine: "claude",
    sessionId: "s-1",
    workspacePath: "/tmp/ws",
    runId: "run-1",
    revision: 1,
    title: "重构方案",
    content: "# 计划\n\n第一步做 A，第二步做 B。",
    contentHash: "hash-1",
    complete: true,
    reviewKind: "native_request",
    nativePlanId: null,
    execPermission: "manual",
    status: "awaiting_review",
    execution: "not_started",
    decisionIntentAt: null,
    appliedAt: null,
    createdAt: 1000,
    updatedAt: 1000,
    supersededBy: null,
    ...over,
  };
}

export function planMessage(record: PlanReview): Message {
  return {
    seq: 2,
    role: "plan_review",
    text: record.title,
    ts: null,
    planReview: record,
  };
}

export function deps(): EngineEventDeps {
  return {
    set: useChatStore.setState,
    get: useChatStore.getState,
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}

export function draftEvent(text: string, replace = false, planId = "p-1"): ChatEngineEvent {
  return {
    runId: "run-1",
    sessionId: "s-1",
    engine: "claude",
    seq: 1,
    kind: "plan_draft",
    data: { planId, text, replace },
  };
}

export function reviewEvent(over: Partial<PlanReview> = {}): ChatEngineEvent {
  return {
    runId: "run-1",
    sessionId: "s-1",
    engine: "claude",
    seq: 2,
    kind: "plan_review",
    data: recordOf(over),
  };
}

export function settledEvent(
  planId = "p-1",
  revision = 1,
  status = "approved",
): ChatEngineEvent {
  return {
    runId: "run-1",
    sessionId: "s-1",
    engine: "claude",
    seq: 3,
    kind: "plan_review_settled",
    data: { planId, revision, status },
  };
}

export function doneEvent(): ChatEngineEvent {
  return {
    runId: "run-1",
    sessionId: "s-1",
    engine: "claude",
    seq: 4,
    kind: "done",
    data: { usage: null },
  };
}

export function planRows() {
  return (useChatStore.getState().bySession[KEY]?.messages ?? []).filter(
    (m) => m.planReview,
  );
}

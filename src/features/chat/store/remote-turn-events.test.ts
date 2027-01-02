import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { sessionKey, useChatStore } from "../store";
import {
  handleEngineEvents,
  registerPendingRunLifecycle,
  settledRuns,
  unregisterRunLifecycle,
  type ChatEngineEvent,
  type EngineEventDeps,
} from "./engine-events";
import { EMPTY_SESSION, routeRun, runRouting, untrackRun } from "./stream";

const { getState, setState, getInitialState } = useChatStore;
const deps: EngineEventDeps = {
  get: getState,
  set: setState,
  drainQueue: vi.fn(),
  markUnseenIfBackground: vi.fn(),
  upsertSessionMeta: vi.fn(),
};

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.runOnlyPendingTimers();
  vi.useRealTimers();
  for (const runId of runRouting.keys()) {
    unregisterRunLifecycle(runId);
    untrackRun(runId);
  }
  settledRuns.clear();
  setState(getInitialState(), true);
  localStorage.clear();
});

it("shows an external prompt once before the streamed reply in the same session", () => {
  const thread = { engine: "codex", sessionId: "shared-thread", workspacePath: "D:/shared" };
  const key = sessionKey(thread.engine, thread.sessionId, thread.workspacePath);
  const previous = { role: "assistant", text: "Earlier reply", seq: 12, ts: null };
  setState({
    active: thread,
    openTabs: [thread],
    bySession: { [key]: { ...EMPTY_SESSION, messages: [previous] } },
  });

  const identity = { ...thread, runId: "phone-turn", remoteRequestId: "phone-turn" };
  const promptEvent = {
    ...identity,
    kind: "session",
    seq: 1,
    data: thread.sessionId,
    remotePrompt: { text: "Phone prompt", ts: Date.now() },
  } as ChatEngineEvent;
  handleEngineEvents([promptEvent, { ...identity, kind: "delta", seq: 2, data: "Streaming reply" }], deps);
  vi.advanceTimersByTime(150);

  expect(getState().bySession[key]?.messages).toMatchObject([
    previous,
    { role: "user", text: "Phone prompt" },
    { role: "assistant", text: "Streaming reply" },
  ]);

  handleEngineEvents([promptEvent, { ...identity, kind: "done", seq: 3, data: { usage: null } }], deps);
  expect(getState().bySession[key]?.messages.filter((message) => message.role === "user")).toHaveLength(1);
});

it("appends a distinct same-text remote prompt despite observer clock skew and deduplicates replay", () => {
  const thread = { engine: "codex", sessionId: "clock-skew-thread", workspacePath: "D:/shared" };
  const key = sessionKey(thread.engine, thread.sessionId, thread.workspacePath);
  const hostTime = Date.UTC(2026, 11, 8, 2, 0, 0);
  const existing = {
    role: "user",
    text: "Repeat this request",
    seq: 1,
    // The observer clock is one second ahead of the host.
    ts: new Date(hostTime + 1000).toISOString(),
  };
  setState({
    active: thread,
    openTabs: [thread],
    bySession: { [key]: { ...EMPTY_SESSION, messages: [existing] } },
  });

  const event = (requestId: string): ChatEngineEvent => ({
    ...thread,
    runId: `${requestId}-run`,
    remoteRequestId: requestId,
    kind: "session",
    seq: 1,
    data: thread.sessionId,
    remotePrompt: { text: existing.text, ts: hostTime },
  });

  const firstRequest = event("clock-skew-request-1");
  handleEngineEvents([firstRequest], deps);
  // Replaying the same request ID must not add a second copy.
  handleEngineEvents([firstRequest], deps);
  // A different request ID represents a second, valid prompt with the same text.
  handleEngineEvents([event("clock-skew-request-2")], deps);

  const userMessages = getState().bySession[key]?.messages.filter((message) => message.role === "user");
  expect(userMessages).toHaveLength(3);
  expect(userMessages?.map((message) => message.text)).toEqual([
    existing.text,
    existing.text,
    existing.text,
  ]);
});

it("keeps one copy of the user message in the originating store", () => {
  const thread = { engine: "codex", sessionId: "browser-thread", workspacePath: "D:/browser" };
  const key = sessionKey(thread.engine, thread.sessionId, thread.workspacePath);
  const runId = "browser-turn";
  const remotePrompt = { text: "Browser prompt", ts: Date.now() };
  const ownMessage = { seq: 1, role: "user", text: "Browser prompt", ts: new Date(remotePrompt.ts).toISOString() };
  setState({
    active: thread,
    openTabs: [thread],
    bySession: { [key]: { ...EMPTY_SESSION, messages: [ownMessage] } },
  });
  registerPendingRunLifecycle(runId, {
    engine: thread.engine,
    sessionId: thread.sessionId,
    workspace: { id: "browser", path: thread.workspacePath },
    turnId: runId,
    captures: [],
  });
  routeRun(runId, key);

  const event = {
    ...thread,
    runId,
    remoteRequestId: runId,
    kind: "delta",
    seq: 1,
    data: "Reply",
    remotePrompt,
  } as ChatEngineEvent;
  handleEngineEvents([event], deps);
  vi.advanceTimersByTime(150);

  expect(getState().bySession[key]?.messages).toMatchObject([ownMessage, { role: "assistant", text: "Reply" }]);
});

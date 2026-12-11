import { describe, it, expect, vi, beforeEach } from "vitest";
import { dropRunUsage, handleEngineEvents, settledRuns, type EngineEventDeps } from "./engine-events";
import type { Message } from "@/lib/ipc";
import type { ChatStore } from "./types";
import { EMPTY_SESSION, runRouting } from "./stream";
import * as notifications from "@/lib/notifications";

vi.mock("@/lib/notifications", () => ({
  notifyTurnComplete: vi.fn(),
  notifyInterrupted: vi.fn(),
  notifyTurnError: vi.fn(),
  notifyQuestion: vi.fn(),
  notifyPlanReview: vi.fn(),
  notifyPermissionRequest: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    rescanSessions: vi.fn(async () => []),
    usageRecord: vi.fn(async () => {}),
    grantScope: vi.fn(async (path: string) => path),
  },
}));

describe("engine-events notifications", () => {
  const KEY = "claude:s-1:/ws";

  beforeEach(() => {
    vi.clearAllMocks();
    settledRuns.clear();
    runRouting.clear();
    dropRunUsage("r-1");
    dropRunUsage("claude-run");
    dropRunUsage("codex-run");
  });

  function createDeps(initialInterrupted = false, runId = "r-1") {
    runRouting.set(runId, KEY);
    const messages: Message[] = [
      { role: "user", text: "hi", ts: "1", seq: 1 },
      { role: "assistant", text: "hello world", ts: "2", seq: 2, live: true },
    ];
    const session = {
      ...EMPTY_SESSION,
      interrupted: initialInterrupted,
      streaming: true,
      messages,
    };
    const state = {
      bySession: { [KEY]: session },
      openTabs: [],
      streamingByKey: { [KEY]: true },
      retryingByKey: {},
      models: {},
      efforts: {},
    } as unknown as ChatStore;
    const deps: EngineEventDeps = {
      set: (fn) => {
        const patch = typeof fn === "function" ? fn(state) : fn;
        Object.assign(state, patch);
        for (const [key, update] of Object.entries(patch.bySession ?? {})) {
          state.bySession[key] = { ...state.bySession[key], ...update };
        }
      },
      get: () => state,
      drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(),
      upsertSessionMeta: vi.fn(),
    };
    return { state, deps };
  }

  it("triggers notifyTurnComplete on normal onDone when not interrupted", () => {
    const { deps } = createDeps(false);
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "done", data: { usage: null } }],
      deps,
    );
    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "hello world", false);
    expect(notifications.notifyInterrupted).not.toHaveBeenCalled();
    expect(notifications.notifyTurnError).not.toHaveBeenCalled();
  });

  it("stamps host generation time and cache availability onto the completed turn", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "usage",
        genMs: 1200,
        data: { input_tokens: 400, output_tokens: 300, cache_read_input_tokens: 600 },
      },
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "done",
        genMs: 300,
        data: { usage: { input_tokens: 400, output_tokens: 300, cache_read_input_tokens: 600 } },
      },
    ], deps);

    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply?.generationMs).toBe(1500);
    expect(reply?.generationOutputTokens).toBe(300);
    expect(reply?.cacheReadReported).toBe(true);
    expect(reply?.usage).toMatchObject({
      input_tokens: 400,
      output_tokens: 300,
      cache_read_input_tokens: 600,
    });
  });

  it("preserves a cache counter reported mid-turn when done omits the field", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "usage",
        data: { input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 60 },
      },
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "done",
        data: { usage: { input_tokens: 100, output_tokens: 20 } },
      },
    ], deps);

    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply).toMatchObject({
      cacheReadReported: true,
      usage: { output_tokens: 20, cache_read_input_tokens: 60 },
    });
  });

  it("keeps an explicit terminal cache zero instead of a prior nonzero report", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "usage",
        data: { input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 60 },
      },
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "done",
        data: { usage: { input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 0 } },
      },
    ], deps);

    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply).toMatchObject({
      cacheReadReported: true,
      usage: { cache_read_input_tokens: 0 },
    });
  });

  it("does not carry previous-turn usage into a new turn without a usage report", () => {
    const { state, deps } = createDeps();
    const previousReply: Message = {
      role: "assistant", text: "previous reply", ts: "2", seq: 2,
      usage: { input_tokens: 400, output_tokens: 300 }, generationMs: 500,
      generationOutputTokens: 300, cacheReadReported: true,
    };
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      messages: [
        { role: "user", text: "previous", ts: "1", seq: 1 },
        previousReply,
        { role: "user", text: "current", ts: "3", seq: 3 },
      ],
      usage: { input_tokens: 400, output_tokens: 300 },
    };

    handleEngineEvents([
      { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "delta", data: "current reply" },
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 5, kind: "done",
        genMs: 500, data: { usage: null },
      },
    ], deps);

    expect(state.bySession[KEY].messages[1]).toEqual(previousReply);
    expect(state.bySession[KEY].messages[2]).toMatchObject({ role: "user", text: "current" });
    const currentReply = state.bySession[KEY].messages.at(-1);
    expect(currentReply).toMatchObject({ role: "assistant", text: "current reply" });
    expect(currentReply).not.toHaveProperty("usage");
    expect(currentReply).not.toHaveProperty("generationMs");
  });

  it("does not stamp the previous assistant row when the current turn is tool-only", () => {
    const { state, deps } = createDeps();
    const previousReply: Message = {
      role: "assistant", text: "previous reply", ts: "2", seq: 2,
      usage: { input_tokens: 400, output_tokens: 300 }, generationMs: 500,
      generationOutputTokens: 300, cacheReadReported: true,
    };
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      messages: [
        { role: "user", text: "previous", ts: "1", seq: 1 }, previousReply,
        { role: "user", text: "current", ts: "3", seq: 3 },
        { role: "tool", text: "tool", ts: "4", seq: 4 },
      ],
    };

    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "claude", seq: 5, kind: "done",
      genMs: 100, data: { usage: { input_tokens: 100, output_tokens: 10 } },
    }], deps);

    expect(state.bySession[KEY].messages[1]).toEqual(previousReply);
  });

  it.each(["done", "error"] as const)("keeps the same-user reply intact when a resumed tool-only run ends with %s", (kind) => {
    const { state, deps } = createDeps();
    const previousReply: Message = {
      role: "assistant", text: "earlier reply", ts: "2", seq: 2,
      usage: { output_tokens: 90 }, durationMs: 700, generationMs: 500,
      generationOutputTokens: 90, cacheReadReported: true,
    };
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      streaming: false,
      settledRunIds: ["r-1"],
      messages: [
        { role: "user", text: "start background task", ts: "1", seq: 1 },
        previousReply,
      ],
    };
    settledRuns.set("r-1", "done");
    handleEngineEvents([
      { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "turn_resumed", data: null },
      { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "message", data: { role: "tool", text: "search" } },
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 5, kind, genMs: 100,
        data: kind === "done" ? { usage: { output_tokens: 10 } } : "interrupted",
      },
    ], deps);

    expect(state.bySession[KEY].messages[1]).toEqual(previousReply);
  });

  it("sums generation spans only with output from their own reports", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "usage",
        genMs: 300, data: { input_tokens: 20, output_tokens: 60 },
      },
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "message",
        data: { role: "tool", text: "search" },
      },
      {
        runId: "r-1", sessionId: "s-1", engine: "claude", seq: 5, kind: "usage",
        genMs: 200, data: { input_tokens: 30, output_tokens: 40 },
      },
      { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 6, kind: "done", data: { usage: null } },
    ], deps);

    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply).toMatchObject({ generationMs: 500, generationOutputTokens: 100 });
  });

  it("pairs ACP turn-total usage with all disjoint generation spans around tools", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      {
        runId: "r-1", sessionId: "s-1", engine: "omp", seq: 3, kind: "usage",
        genMs: 100, data: { input_tokens: 10 },
      },
      { runId: "r-1", sessionId: "s-1", engine: "omp", seq: 4, kind: "message", data: { role: "tool", text: "search" } },
      {
        runId: "r-1", sessionId: "s-1", engine: "omp", seq: 5, kind: "usage",
        genMs: 200, data: { input_tokens: 20 },
      },
      {
        runId: "r-1", sessionId: "s-1", engine: "omp", seq: 6, kind: "done",
        genMs: 300,
        data: { usage: { input_tokens: 50, output_tokens: 120, context_usage: { input_tokens: 20 } } },
      },
    ], deps);

    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply).toMatchObject({ generationMs: 600, generationOutputTokens: 120 });
  });

  it("sums Codex app-server response reports instead of pairing its last snapshot with run time", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      {
        runId: "r-1", sessionId: "s-1", engine: "codex", seq: 3, kind: "usage",
        genMs: 300, data: { input_tokens: 20, output_tokens: 60 },
      },
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 4, kind: "message", data: { role: "tool", text: "search" } },
      {
        runId: "r-1", sessionId: "s-1", engine: "codex", seq: 5, kind: "usage",
        genMs: 200, data: { input_tokens: 30, output_tokens: 40 },
      },
      {
        runId: "r-1", sessionId: "s-1", engine: "codex", seq: 6, kind: "done",
        data: { usage: { input_tokens: 30, output_tokens: 40 } },
      },
    ], deps);

    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply).toMatchObject({ generationMs: 500, generationOutputTokens: 100 });
  });

  it("pairs a terminal-only Codex CLI report with its own turn window", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "codex", seq: 3, kind: "done",
      genMs: 2400, data: { usage: { input_tokens: 300, output_tokens: 120 } },
    }], deps);

    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply).toMatchObject({ generationMs: 2400, generationOutputTokens: 120 });
  });

  it("omits speed when the terminal event adds an unreported response span", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      {
        runId: "r-1", sessionId: "s-1", engine: "opencode", seq: 3, kind: "usage",
        genMs: 300, data: { input_tokens: 20, output_tokens: 60 },
      },
      {
        runId: "r-1", sessionId: "s-1", engine: "opencode", seq: 4, kind: "done",
        genMs: 200, data: { usage: { input_tokens: 30, output_tokens: 40 } },
      },
    ], deps);

    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply).not.toHaveProperty("generationMs");
    expect(reply).not.toHaveProperty("generationOutputTokens");
  });

  it("keeps interleaved CLI usage and generation metrics bound to each session", () => {
    const { state, deps } = createDeps(false, "claude-run");
    const otherKey = "codex:s-2:/other";
    runRouting.set("codex-run", otherKey);
    state.bySession[otherKey] = {
      ...EMPTY_SESSION,
      streaming: true,
      activeModel: "gpt-6.2-codex",
      activeProvider: "codex-channel",
      messages: [
        { role: "user", text: "second", ts: "3", seq: 1 },
        { role: "assistant", text: "codex reply", ts: "4", seq: 2, live: true },
      ],
    };
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      activeModel: "claude-sonnet",
      activeProvider: "claude-channel",
    };

    handleEngineEvents([
      {
        runId: "claude-run", sessionId: "s-1", engine: "claude", seq: 3, kind: "usage",
        genMs: 900,
        data: { input_tokens: 100, output_tokens: 90, cache_read_input_tokens: 400 },
      },
      {
        runId: "codex-run", sessionId: "s-2", engine: "codex", seq: 3, kind: "usage",
        genMs: 2400,
        data: { input_tokens: 300, output_tokens: 120, cached_input_tokens: 700 },
      },
      { runId: "codex-run", sessionId: "s-2", engine: "codex", seq: 4, kind: "done", data: { usage: null } },
      { runId: "claude-run", sessionId: "s-1", engine: "claude", seq: 4, kind: "done", data: { usage: null } },
    ], deps);

    const claudeReply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    const codexReply = state.bySession[otherKey].messages.find((message) => message.role === "assistant");
    expect(claudeReply).toMatchObject({
      generationMs: 900,
      cacheReadReported: true,
      model: "claude-sonnet",
      usage: { output_tokens: 90, cache_read_input_tokens: 400 },
    });
    expect(codexReply).toMatchObject({
      generationMs: 2400,
      cacheReadReported: true,
      model: "gpt-6.2-codex",
      usage: { output_tokens: 120, cache_read_input_tokens: 700 },
    });
    expect(claudeReply?.generationMs).not.toBe(codexReply?.generationMs);
    expect(state.bySession[KEY].activeProvider).toBe("claude-channel");
    expect(state.bySession[otherKey].activeProvider).toBe("codex-channel");
  });

  it("does NOT trigger notifyInterrupted onDone when user manually interrupted", () => {
    const { deps } = createDeps(true);
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "done", data: { usage: null } }],
      deps,
    );
    expect(notifications.notifyTurnComplete).not.toHaveBeenCalled();
    expect(notifications.notifyInterrupted).not.toHaveBeenCalled();
    expect(notifications.notifyTurnError).not.toHaveBeenCalled();
  });

  it("does NOT trigger notifications onError when user manually interrupted", () => {
    const { deps } = createDeps(true);
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "error", data: "stream closed" }],
      deps,
    );
    expect(notifications.notifyTurnError).not.toHaveBeenCalled();
    expect(notifications.notifyInterrupted).not.toHaveBeenCalled();
  });

  it("triggers notifyInterrupted onError when API/stream is disconnected and user did not interrupt", () => {
    const { deps } = createDeps(false);
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "error", data: "dsh 会话流中断：连接超时" }],
      deps,
    );
    expect(notifications.notifyInterrupted).toHaveBeenCalledWith(KEY, "dsh 会话流中断：连接超时");
    expect(notifications.notifyTurnError).not.toHaveBeenCalled();
  });

  it("triggers notifyTurnError onError on general errors when user did not interrupt", () => {
    const { deps } = createDeps(false);
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "error", data: "401 Unauthorized" }],
      deps,
    );
    expect(notifications.notifyTurnError).toHaveBeenCalledWith(KEY, "401 Unauthorized");
    expect(notifications.notifyInterrupted).not.toHaveBeenCalled();
  });

  it("triggers notifyQuestion on a pending question card", () => {
    const { deps } = createDeps(false);
    handleEngineEvents(
      [
        {
          runId: "r-1",
          sessionId: "s-1",
          engine: "claude",
          seq: 3,
          kind: "question",
          data: {
            requestId: "q-1",
            input: {
              questions: [
                { question: "是否删除该文件？", header: "确认", options: [{ label: "Yes" }, { label: "No" }] },
              ],
            },
          },
        },
      ],
      deps,
    );
    expect(notifications.notifyQuestion).toHaveBeenCalledWith(KEY, "是否删除该文件？");
  });

  it("does NOT trigger notifyQuestion for a replayed (duplicate) question frame", () => {
    const { deps } = createDeps(false);
    const event = {
      runId: "r-1",
      sessionId: "s-1",
      engine: "claude",
      seq: 3,
      kind: "question" as const,
      data: {
        requestId: "q-1",
        input: {
          questions: [
            { question: "是否删除该文件？", header: "确认", options: [{ label: "Yes" }, { label: "No" }] },
          ],
        },
      },
    };
    handleEngineEvents([event], deps);
    handleEngineEvents([event], deps);
    expect(notifications.notifyQuestion).toHaveBeenCalledTimes(1);
  });

  it("keeps the text streamed before a replayed question frame", () => {
    // The duplicate frame drains the buffered chunks to fold them in before
    // the card; returning early on the duplicate must not throw them away.
    const { state, deps } = createDeps(false);
    const question = {
      runId: "r-1",
      sessionId: "s-1",
      engine: "claude",
      seq: 3,
      kind: "question" as const,
      data: { requestId: "q-1", input: { questions: [{ question: "继续吗？", header: "确认", options: [] }] } },
    };
    handleEngineEvents(
      [
        question,
        { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "delta", data: "still streaming" },
        { ...question, seq: 5 },
      ],
      deps,
    );
    const texts = state.bySession[KEY].messages.map((m) => m.text);
    expect(texts).toContain("still streaming");
    expect(state.bySession[KEY].messages.filter((m) => m.role === "question")).toHaveLength(1);
  });

  it("keeps the text streamed before a duplicate denial", () => {
    const { state, deps } = createDeps(false);
    const denied = (seq: number) =>
      ({ runId: "r-1", sessionId: "s-1", engine: "claude", seq, kind: "permission_denied", data: { tool: "Read", path: "/etc/hosts", message: "" } }) as const;
    handleEngineEvents(
      [denied(3), { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "delta", data: "still streaming" }, denied(5)],
      deps,
    );
    expect(state.bySession[KEY].messages.map((m) => m.text)).toContain("still streaming");
    expect(state.bySession[KEY].messages.filter((m) => m.role === "grant")).toHaveLength(1);
  });

  it("triggers notifyPermissionRequest on a pending grant card", () => {
    const { deps } = createDeps(false);
    handleEngineEvents(
      [
        {
          runId: "r-1",
          sessionId: "s-1",
          engine: "claude",
          seq: 3,
          kind: "permission_denied",
          data: { tool: "Bash", path: "/src/sensitive" },
        },
      ],
      deps,
    );
    expect(notifications.notifyPermissionRequest).toHaveBeenCalledWith(KEY, "/src/sensitive", "Bash");
  });

  it("hands a denial without a path its message, so the notice is not a bare \"directory\"", () => {
    const { deps } = createDeps(false);
    handleEngineEvents(
      [
        {
          runId: "r-1",
          sessionId: "s-1",
          engine: "claude",
          seq: 3,
          kind: "permission_denied",
          data: { tool: "Bash", path: null, message: "Claude requested permissions to use Bash" },
        },
      ],
      deps,
    );
    expect(notifications.notifyPermissionRequest).toHaveBeenCalledWith(
      KEY,
      "",
      "Claude requested permissions to use Bash",
    );
  });

  it("does NOT trigger notifyPermissionRequest for a duplicate grant card", () => {
    const { deps } = createDeps(false);
    const event = {
      runId: "r-1",
      sessionId: "s-1",
      engine: "claude",
      seq: 3,
      kind: "permission_denied" as const,
      data: { tool: "Bash", path: "/src/sensitive" },
    };
    handleEngineEvents([event], deps);
    // The same denial rides the run twice (mid-turn tool_result, then the
    // final result's permission_denials): the still-pending card makes the
    // second frame a duplicate, so no second notification may fire.
    handleEngineEvents([{ ...event, seq: 4 }], deps);
    expect(notifications.notifyPermissionRequest).toHaveBeenCalledTimes(1);
  });

  it("triggers notifyPlanReview when a plan revision enters awaiting_review", () => {
    const { deps } = createDeps(false);
    const record = {
      planId: "p-1",
      engine: "claude",
      sessionId: "s-1",
      workspacePath: "/ws",
      runId: "r-1",
      revision: 1,
      title: "实施方案A",
      content: "# 方案",
      contentHash: "h1",
      complete: true,
      reviewKind: "plan" as const,
      nativePlanId: null,
      execPermission: "default",
      status: "awaiting_review" as const,
      execution: "pending" as const,
      decisionIntentAt: null,
      appliedAt: null,
      createdAt: 1,
      updatedAt: 2,
      supersededBy: null,
    };
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "plan_review", data: record }],
      deps,
    );
    expect(notifications.notifyPlanReview).toHaveBeenCalledWith(KEY, "实施方案A");
  });

  it("does NOT trigger notifyPlanReview for non-awaiting statuses", () => {
    const { deps } = createDeps(false);
    const record = {
      planId: "p-1",
      engine: "claude",
      sessionId: "s-1",
      workspacePath: "/ws",
      runId: "r-1",
      revision: 1,
      title: "实施方案A",
      content: "# 方案",
      contentHash: "h1",
      complete: true,
      reviewKind: "plan" as const,
      nativePlanId: null,
      execPermission: "default",
      status: "approved" as const,
      execution: "pending" as const,
      decisionIntentAt: null,
      appliedAt: null,
      createdAt: 1,
      updatedAt: 2,
      supersededBy: null,
    };
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "plan_review", data: record }],
      deps,
    );
    expect(notifications.notifyPlanReview).not.toHaveBeenCalled();
  });

  function planRecord(status: string, revision = 1) {
    return {
      planId: "p-1",
      engine: "claude",
      sessionId: "s-1",
      workspacePath: "/ws",
      runId: "r-1",
      revision,
      title: "实施方案A",
      content: "# 方案",
      contentHash: `h${revision}`,
      complete: true,
      reviewKind: "plan" as const,
      nativePlanId: null,
      execPermission: "default",
      status,
      execution: "pending" as const,
      decisionIntentAt: null,
      appliedAt: null,
      createdAt: 1,
      updatedAt: 2,
      supersededBy: null,
    };
  }

  const doneEvent = (seq: number) =>
    ({ runId: "r-1", sessionId: "s-1", engine: "claude", seq, kind: "done", data: { usage: null } }) as const;

  it("does not resurface the previous turn's answer when this turn wrote no text", () => {
    const { state, deps } = createDeps(false);
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      messages: [
        { role: "user", text: "q1", ts: "1", seq: 1 },
        { role: "assistant", text: "OLD ANSWER FROM TURN 1", ts: "2", seq: 2 },
        { role: "user", text: "q2: just run the tests", ts: "3", seq: 3 },
        { role: "tool", text: "pnpm test", ts: "4", seq: 4 },
      ],
    };
    handleEngineEvents([doneEvent(9)], deps);
    // "" lets notifyTurnComplete fall back to its generic body.
    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "", false);
  });

  // Whether the card's own notice actually went out is settled inside
  // notifyTurnComplete (src/lib/notifications.test.ts); here the turn only
  // reports that it left a pending card.
  it("reports a plan left awaiting review to the completed notice", () => {
    const { deps } = createDeps(false);
    handleEngineEvents(
      [
        { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "plan_review", data: planRecord("awaiting_review") },
        doneEvent(4),
      ],
      deps,
    );
    expect(notifications.notifyPlanReview).toHaveBeenCalledTimes(1);
    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, expect.any(String), true);
  });

  it("a grant card the turn worked around does not hold back the completed notice", () => {
    // permission_denied is not terminal: the CLI keeps going after it.
    const { deps } = createDeps(false);
    handleEngineEvents(
      [
        { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "permission_denied", data: { tool: "Bash", path: "/src/x" } },
        { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "delta", data: "Worked around it" },
        doneEvent(5),
      ],
      deps,
    );
    expect(notifications.notifyPermissionRequest).toHaveBeenCalledTimes(1);
    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "Worked around it", false);
  });

  it("a turn that ends on a denial reports its grant card to the completed notice", () => {
    // Claude's stdio denials only surface on the result line, right before
    // done: the card is the turn's last row, and its notice speaks for the end.
    const { deps } = createDeps(false);
    handleEngineEvents(
      [
        { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "permission_denied", data: { tool: "Bash", path: null, message: "" } },
        doneEvent(4),
      ],
      deps,
    );
    expect(notifications.notifyPermissionRequest).toHaveBeenCalledWith(KEY, "", "Bash");
    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, expect.any(String), true);
  });

  it("matches the result line's copy of a denial to its mid-turn card by tool call id", () => {
    // A hard block scraped "/etc" out of the error text mid-turn; the result
    // line's copy of the same call has no path and no text. Matched by path
    // or text it became a second, trailing card: a second grant notice, and
    // the completed notice skipped.
    const { state, deps } = createDeps(false);
    const denied = (seq: number, data: Record<string, unknown>) =>
      ({ runId: "r-1", sessionId: "s-1", engine: "claude", seq, kind: "permission_denied", data }) as const;
    handleEngineEvents(
      [
        denied(3, { tool: "Bash", path: "/etc", message: "cd /etc was blocked. For security…", toolUseId: "toolu_7" }),
        { runId: "r-1", sessionId: "s-1", engine: "claude", seq: 4, kind: "delta", data: "Listed it another way" },
        denied(5, { tool: "Bash", path: null, message: "", toolUseId: "toolu_7" }),
        doneEvent(6),
      ],
      deps,
    );
    const grants = state.bySession[KEY].messages.filter((m) => m.role === "grant");
    expect(grants).toHaveLength(1);
    expect(notifications.notifyPermissionRequest).toHaveBeenCalledTimes(1);
    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "Listed it another way", false);
  });

  it("does not bring back a card the user declined when the result line repeats its call", () => {
    const { state, deps } = createDeps(false);
    const denied = (seq: number, data: Record<string, unknown>) =>
      ({ runId: "r-1", sessionId: "s-1", engine: "claude", seq, kind: "permission_denied", data }) as const;
    handleEngineEvents([denied(3, { tool: "Read", path: "/etc/hosts", message: "denied", toolUseId: "toolu_8" })], deps);
    const card = state.bySession[KEY].messages.find((m) => m.role === "grant")!;
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      messages: state.bySession[KEY].messages.map((m) =>
        m === card ? { ...m, grant: { ...m.grant!, status: "declined" as const } } : m,
      ),
    };
    handleEngineEvents([denied(4, { tool: "Read", path: "/etc/hosts", message: "", toolUseId: "toolu_8" })], deps);
    expect(state.bySession[KEY].messages.filter((m) => m.role === "grant")).toHaveLength(1);
    expect(notifications.notifyPermissionRequest).toHaveBeenCalledTimes(1);
  });

  it("still sends the completed notice once the turn's question was answered", () => {
    const { state, deps } = createDeps(false);
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      messages: [
        { role: "user", text: "hi", ts: "1", seq: 1 },
        {
          role: "question",
          text: "继续吗？",
          ts: "2",
          seq: 2,
          question: { requestId: "q-1", runId: "r-1", questions: [], status: "answered" },
        },
        { role: "assistant", text: "done now", ts: "3", seq: 3 },
      ],
    };
    handleEngineEvents([doneEvent(9)], deps);
    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "done now", false);
  });

  it("a grant card left pending by an earlier turn does not silence this turn", () => {
    const { state, deps } = createDeps(false);
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      messages: [
        { role: "user", text: "q1", ts: "1", seq: 1 },
        { role: "grant", text: "", path: "/old", ts: "2", seq: 2, grant: { status: "pending" } },
        { role: "user", text: "q2", ts: "3", seq: 3 },
        { role: "assistant", text: "answer 2", ts: "4", seq: 4 },
      ],
    };
    handleEngineEvents([doneEvent(9)], deps);
    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "answer 2", false);
  });

  it("notifies a plan revision once, even when the same revision is broadcast again", () => {
    const { deps } = createDeps(false);
    const frame = (seq: number, revision: number) => ({
      runId: "r-1",
      sessionId: "s-1",
      engine: "claude",
      seq,
      kind: "plan_review" as const,
      data: planRecord("awaiting_review", revision),
    });
    handleEngineEvents([frame(3, 1)], deps);
    handleEngineEvents([frame(4, 1)], deps);
    expect(notifications.notifyPlanReview).toHaveBeenCalledTimes(1);
    // A new revision is a new plan to review.
    handleEngineEvents([frame(5, 2)], deps);
    expect(notifications.notifyPlanReview).toHaveBeenCalledTimes(2);
  });

  it("does not notify a stale awaiting frame the card already settled past", () => {
    const { deps } = createDeps(false);
    const frame = (seq: number, status: string) => ({
      runId: "r-1",
      sessionId: "s-1",
      engine: "claude",
      seq,
      kind: "plan_review" as const,
      data: planRecord(status),
    });
    handleEngineEvents([frame(3, "approved")], deps);
    handleEngineEvents([frame(4, "awaiting_review")], deps);
    expect(notifications.notifyPlanReview).not.toHaveBeenCalled();
  });

  it.each(["deferred", "submitting"])(
    "does not notify again when a replayed frame moves a %s plan back to awaiting",
    (settled) => {
      const { deps } = createDeps(false);
      const frame = (seq: number, status: string) => ({
        runId: "r-1",
        sessionId: "s-1",
        engine: "claude",
        seq,
        kind: "plan_review" as const,
        data: planRecord(status),
      });
      handleEngineEvents([frame(3, "awaiting_review")], deps);
      handleEngineEvents([frame(4, settled)], deps);
      handleEngineEvents([frame(5, "awaiting_review")], deps);
      expect(notifications.notifyPlanReview).toHaveBeenCalledTimes(1);
    },
  );

  it("classifies a 'timed out' turn error as an interruption", () => {
    const { deps } = createDeps(false);
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "codex", seq: 3, kind: "error", data: "turn/start timed out" }],
      deps,
    );
    expect(notifications.notifyInterrupted).toHaveBeenCalledWith(KEY, "turn/start timed out");
    expect(notifications.notifyTurnError).not.toHaveBeenCalled();
  });
});

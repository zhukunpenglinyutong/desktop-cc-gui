import { describe, it, expect, vi, beforeEach } from "vitest";
import { dropRunUsage, handleEngineEvents, hasRunGenerationMetrics, isRunSettled, settledRuns, type EngineEventDeps } from "./engine-events";
import { ipc, type Message } from "@/lib/ipc";
import { selectActiveMonitorStatuses } from "../active-monitor";
import i18n from "@/lib/i18n";
import { turnPerformance } from "../components/turn-performance";
import type { ChatStore } from "./types";
import { EMPTY_SESSION, runRouting, stoppingRuns } from "./stream";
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
      { role: "assistant", text: "hello world", ts: "2", seq: 2, live: true, runId },
    ];
    const session = {
      ...EMPTY_SESSION,
      interrupted: initialInterrupted,
      streaming: true,
      messages,
    };
    const state = {
      bySession: { [KEY]: session },
      pendingPlanReviewsByKey: {},
      openTabs: [],
      streamingByKey: { [KEY]: true as const },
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

  it.each(["answered", "dismissed"] as const)("clears an observer's OMP permission with the reported status %s", (status) => {
    const { state, deps } = createDeps(false);
    const event = { runId: "r-1", sessionId: "s-1", engine: "omp" };
    handleEngineEvents([{ ...event, seq: 1, kind: "question", data: {
      requestId: "permission", input: { ompAcpPermission: {}, questions: [{ question: "Proceed?", options: [{ label: "Allow" }] }] },
    } }], deps);
    expect(selectActiveMonitorStatuses(state)[KEY]).toBe("permission");
    handleEngineEvents([{ ...event, seq: 2, kind: "question_settled", data: { requestId: "permission", status } }], deps);
    expect(state.bySession[KEY].messages.at(-1)?.question?.status).toBe(status);
    expect(selectActiveMonitorStatuses(state)[KEY]).toBe("running");
  });

  it("keeps concurrent run rows live when a message snapshot or question settles another run", () => {
    const { state, deps } = createDeps(false, "r-1");
    const other: Message = {
      role: "assistant", text: "other run", ts: "3", seq: 3, live: true, runId: "r-2",
    };
    state.bySession[KEY].messages.push(other);
    runRouting.set("r-2", KEY);

    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "codex", seq: 4, kind: "message",
      data: { role: "assistant", text: "snapshot" },
    }], deps);
    expect(state.bySession[KEY].messages.find((message) => message.runId === "r-2")).toMatchObject({
      text: "other run", live: true,
    });

    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "claude", seq: 5, kind: "question",
      data: { requestId: "q-r1", input: { questions: [{ question: "Continue?", options: [] }] } },
    }], deps);
    expect(state.bySession[KEY].messages.find((message) => message.runId === "r-2")).toMatchObject({
      text: "other run", live: true,
    });
  });

  it.each(["done", "error"] as const)("keeps the shared session running and queue parked when %s settles while another run is active", (kind) => {
    const { state, deps } = createDeps(false, "r-1");
    state.bySession[KEY].messages.push({
      role: "assistant", text: "other run", ts: "3", seq: 3, live: true, runId: "r-2",
    });
    runRouting.set("r-2", KEY);

    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "codex", seq: 4, kind,
      data: kind === "done" ? { usage: null } : "Engine failed",
    } as never], deps);

    expect(state.bySession[KEY].streaming).toBe(true);
    expect(state.streamingByKey[KEY]).toBe(true);
    expect(state.bySession[KEY].messages.find((row) => row.runId === "r-2")?.live).toBe(true);
    expect(deps.drainQueue).not.toHaveBeenCalled();
  });

  it("ignores a duplicate turn_resumed after resumed output and usage arrive", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "codex", seq: 3, kind: "done", data: { usage: null },
    }], deps);
    const resume = { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 4, kind: "turn_resumed" as const, data: null };
    handleEngineEvents([resume], deps);
    handleEngineEvents([
      { ...resume, seq: 5, kind: "message", data: { role: "assistant", text: "new output" } },
      { ...resume, seq: 6, kind: "usage", genMs: 250, data: { input_tokens: 4, output_tokens: 7 } },
    ], deps);
    const resumedRow = state.bySession[KEY].messages.at(-1);
    handleEngineEvents([{ ...resume, seq: 7 }], deps);

    expect(state.bySession[KEY].messages.at(-1)).toBe(resumedRow);
    expect(resumedRow).toMatchObject({ text: "new output", runId: "r-1" });
    expect(hasRunGenerationMetrics("r-1")).toBe(true);
    expect(state.bySession[KEY].streaming).toBe(true);
    expect(isRunSettled("r-1", deps)).toBe(false);
    handleEngineEvents([{ ...resume, seq: 8, kind: "done", data: { usage: null } }], deps);
    expect(state.bySession[KEY].messages.at(-1)).toMatchObject({
      text: "new output", generationMs: 250, generationOutputTokens: 7, usage: { output_tokens: 7 },
    });
    expect(hasRunGenerationMetrics("r-1")).toBe(false);
    expect(isRunSettled("r-1", deps)).toBe(true);
  });

  it("settles a late question by run and request after error without touching a newer run", () => {
    const { state, deps } = createDeps(false);
    const event = { sessionId: "s-1", engine: "claude" };
    const ask = (runId: string, seq: number, requestId: string) => ({
      ...event, runId, seq, kind: "question" as const,
      data: { requestId, input: { questions: [{ question: "Which option?", options: [{ label: "A" }] }] } },
    });
    const settle = (runId: string, seq: number, requestId: string) => ({
      ...event, runId, seq, kind: "question_settled" as const, data: { requestId },
    });
    handleEngineEvents([
      ask("r-1", 3, "ask"),
      ask("r-1", 4, "other"),
      { ...event, runId: "r-1", seq: 5, kind: "error", data: "stream closed" },
    ], deps);
    expect(selectActiveMonitorStatuses(state)).toEqual({ [KEY]: "question" });

    runRouting.set("r-2", KEY);
    handleEngineEvents([ask("r-2", 1, "ask"), settle("r-1", 6, "ask")], deps);
    const statuses = () => state.bySession[KEY].messages.flatMap(({ question }) => question
      ? [[question.runId, question.requestId, question.status]]
      : []);
    expect(statuses()).toEqual([
      ["r-1", "ask", "cancelled"],
      ["r-1", "other", "pending"],
      ["r-2", "ask", "pending"],
    ]);
    expect(runRouting.has("r-1")).toBe(false);

    handleEngineEvents([settle("r-1", 7, "other"), settle("r-2", 2, "ask")], deps);
    expect(selectActiveMonitorStatuses(state)).toEqual({ [KEY]: "running" });
    handleEngineEvents([{ ...event, runId: "r-2", seq: 3, kind: "done", data: { usage: null } }], deps);
    expect(selectActiveMonitorStatuses(state)).toEqual({});
  });

  it("keeps only Claude denials with an actionable directory in the approval monitor", () => {
    const { state, deps } = createDeps(false);
    const event = { runId: "r-1", sessionId: "s-1", engine: "claude" };
    handleEngineEvents([
      { ...event, seq: 3, kind: "permission_denied", data: { tool: "Bash", path: null, message: "Command denied" } },
      { ...event, seq: 4, kind: "delta", data: "Finished another way" },
      { ...event, seq: 5, kind: "done", data: { usage: null } },
    ], deps);
    expect(state.bySession[KEY].messages).toContainEqual(expect.objectContaining({ role: "grant", path: null }));
    expect(selectActiveMonitorStatuses(state)).toEqual({});

    runRouting.set("r-2", KEY);
    handleEngineEvents([
      { ...event, runId: "r-2", seq: 1, kind: "permission_denied", data: { tool: "Read", path: "/outside/file" } },
      { ...event, runId: "r-2", seq: 2, kind: "done", data: { usage: null } },
    ], deps);
    expect(selectActiveMonitorStatuses(state)).toEqual({ [KEY]: "permission" });
  });

  it("localizes Qoder login and unsafe model errors before displaying them", () => {
    const { state, deps } = createDeps(false);
    const loginMessage = i18n.t("chat.qoderMcpLoginIncomplete");
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "qoder-cn", seq: 3, kind: "error", data: "CCGUI_QODER_MCP_LOGIN_INCOMPLETE" }],
      deps,
    );
    expect(state.bySession[KEY].error).toBe(loginMessage);
    expect(notifications.notifyTurnError).toHaveBeenCalledWith(KEY, loginMessage);

    vi.clearAllMocks();
    const modelMessage = i18n.t("chat.qoderModelIdUnsupported");
    const next = createDeps(false, "r-2");
    handleEngineEvents(
      [{ runId: "r-2", sessionId: "s-1", engine: "qoder-cn", seq: 3, kind: "error", data: "CCGUI_QODER_MODEL_ID_UNSUPPORTED" }],
      next.deps,
    );
    expect(next.state.bySession[KEY].error).toBe(modelMessage);
  });

  it.each([
    {
      kind: "question" as const, role: "question",
      data: { requestId: "q-1", input: { questions: [{ question: "继续吗？", header: "确认", options: [] }] } },
    },
    {
      kind: "question" as const, role: "question",
      data: { requestId: "q-permission", permission: { toolName: "Read", input: { file_path: "a" } } },
    },
    {
      kind: "permission_denied" as const, role: "grant",
      data: { tool: "Read", path: "/etc/hosts", message: "" },
    },
  ])("settles text before a new $kind but keeps both channels live across replays (#%#)", ({ kind, role, data }) => {
    const { state, deps } = createDeps(false);
    state.bySession[KEY].messages[1] = { ...state.bySession[KEY].messages[1], live: false };
    const event = { runId: "r-1", sessionId: "s-1", engine: "claude" };
    const card = (seq: number) => ({ ...event, seq, kind, data });
    handleEngineEvents([
      { ...event, seq: 3, kind: "delta", data: "before" }, card(4),
      { ...event, seq: 5, kind: "delta", data: "still streaming" },
      { ...event, seq: 6, kind: "thinking", data: "思" }, card(7),
    ], deps);
    const first = state.bySession[KEY].messages;
    expect(first.slice(2)).toMatchObject([
      { seq: 3, role: "assistant", text: "before", live: false },
      { seq: 4, role },
      { seq: 5, role: "assistant", text: "still streaming", live: true },
      { seq: 6, role: "thinking", text: "思", live: true },
    ]);
    handleEngineEvents([card(8)], deps);
    expect(state.bySession[KEY].messages).toBe(first);
    handleEngineEvents([
      { ...event, seq: 9, kind: "thinking", data: "考" },
      { ...event, seq: 10, kind: "delta", data: " 🙂" }, card(11),
    ], deps);
    const next = state.bySession[KEY].messages;
    expect(next.filter(m => m.role === role)).toHaveLength(1);
    expect(next[3]).toBe(first[3]);
    expect(next.slice(4)).toMatchObject([
      { seq: 5, role: "assistant", text: "still streaming 🙂", live: true },
      { seq: 6, role: "thinking", text: "思考", live: true },
    ]);
    expect(ipc.grantScope).toHaveBeenCalledTimes(role === "grant" ? 1 : 0);
    expect(notifications.notifyQuestion).toHaveBeenCalledTimes(role === "question" ? 1 : 0);
  });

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

  it("keeps previous occupancy off a reply with explicit all-zero billing and a window", () => {
    const { state, deps } = createDeps();
    const previous = { input_tokens: 40, output_tokens: 30, cache_read_input_tokens: 60 };
    state.bySession[KEY].usage = previous;
    const zero = {
      input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 0, cache_creation_input_tokens: 0,
      model_context_window: 128_000,
    };
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "done", genMs: 100,
      data: { usage: zero },
    }], deps);
    const session = state.bySession[KEY];
    expect(session.usage).toEqual(zero);
    const reply = session.messages.at(-1)!;
    expect(reply.usage).toEqual(zero);
    expect(reply.cacheReadReported).toBe(true);
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported, reply.generationOutputTokens))
      .toMatchObject({ tokensPerSecond: null, cacheHitPercent: null });
  });

  it.each([
    { read: { cache_read_input_tokens: 0 }, expected: 0 },
    { read: {}, expected: null },
  ])("distinguishes terminal cache evidence $read with positive input", ({ read, expected }) => {
    const { state, deps } = createDeps();
    state.bySession[KEY].usage = { input_tokens: 40, output_tokens: 30, cache_read_input_tokens: 60 };
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "done",
      data: { usage: { input_tokens: 50, output_tokens: 0, model_context_window: 128_000, ...read } },
    }], deps);
    const reply = state.bySession[KEY].messages.at(-1)!;
    expect(reply.usage).toMatchObject({ input_tokens: 50, output_tokens: 0 });
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported).cacheHitPercent).toBe(expected);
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

  it.each(["done", "error"] as const)("does not stamp earlier history loaded during a tool-only run ending with %s", (kind) => {
    const { state, deps } = createDeps();
    state.bySession[KEY].messages = [{ role: "user", text: "current", ts: "3", seq: 10 }];
    state.bySession[KEY].turnStartedAt = Date.now() - 100;
    handleEngineEvents([{ runId: "r-1", sessionId: "s-1", engine: "codex", seq: 1, kind: "message", data: { role: "tool", text: "search" } }], deps);
    const olderReply: Message = { role: "assistant", text: "older page", ts: "1", seq: 2, usage: { output_tokens: 90 }, generationMs: 500, durationMs: 700, cacheReadReported: true };
    state.bySession[KEY].messages = [olderReply, ...state.bySession[KEY].messages];
    handleEngineEvents([{ runId: "r-1", sessionId: "s-1", engine: "codex", seq: 2, kind, genMs: 100, data: kind === "done" ? { usage: { output_tokens: 10 } } : "interrupted" }], deps);
    expect(state.bySession[KEY].messages[0]).toBe(olderReply);
  });

  it.each(["delta", "message"] as const)("stamps only the reply actually created by %s after a history page loads", (kind) => {
    const { state, deps } = createDeps();
    const olderReply: Message = { role: "assistant", text: "older page", ts: "1", seq: 2, usage: { output_tokens: 90 } };
    state.bySession[KEY].messages = [olderReply, { role: "user", text: "current", ts: "3", seq: 10 }];
    handleEngineEvents([
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 1, kind, data: kind === "delta" ? "new reply" : { role: "assistant", text: "new reply" } },
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 2, kind: "done", genMs: 100, data: { usage: { output_tokens: 10 } } },
    ], deps);
    expect(state.bySession[KEY].messages[0]).toBe(olderReply);
    expect(state.bySession[KEY].messages.at(-1)).toMatchObject({ text: "new reply", generationMs: 100, generationOutputTokens: 10 });
  });

  it("hides speed for an 800 ms uncounted span followed by 40 tokens in 200 ms", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 3, kind: "usage", genMs: 800, data: { input_tokens: 20 } },
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 4, kind: "message", data: { role: "tool", text: "search" } },
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 5, kind: "usage", genMs: 200, data: { input_tokens: 20, output_tokens: 40 } },
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 6, kind: "done", data: { usage: { input_tokens: 20, output_tokens: 40 } } },
    ], deps);
    const reply = state.bySession[KEY].messages.find((message) => message.role === "assistant");
    expect(reply).not.toHaveProperty("generationMs");
    expect(reply).not.toHaveProperty("generationOutputTokens");
  });

  it("hides cache rate when a later step omits its cache counter", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 3, kind: "usage", genMs: 100, data: { input_tokens: 20, output_tokens: 10, cache_read_input_tokens: 30 } },
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 4, kind: "usage", genMs: 100, data: { input_tokens: 20, output_tokens: 10 } },
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 5, kind: "done", data: { usage: { input_tokens: 20, output_tokens: 10 } } },
    ], deps);
    expect(state.bySession[KEY].messages.find((message) => message.role === "assistant")?.cacheReadReported).toBe(false);
  });

  it("does not recreate turn usage tracking from a usage event after done", () => {
    const { state, deps } = createDeps();
    state.bySession[KEY].messages = [{ role: "user", text: "current", ts: "1", seq: 1 }];
    const refreshSessionUsage = vi.fn(async () => {});
    deps.refreshSessionUsage = refreshSessionUsage;
    handleEngineEvents([
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 3, kind: "delta", data: "reply" },
      { runId: "r-1", sessionId: "s-1", engine: "codex", seq: 4, kind: "done", data: { usage: { input_tokens: 20, output_tokens: 10 } } },
    ], deps);
    expect(state.bySession[KEY].turnUsage).toBeNull();

    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "codex", seq: 5, kind: "usage",
      data: { input_tokens: 30, output_tokens: 15, model_context_window: 128_000 },
    }], deps);

    expect(state.bySession[KEY].turnUsage).toBeNull();
    expect(refreshSessionUsage).toHaveBeenCalledWith(KEY);
    expect(state.bySession[KEY].messages.at(-1)).toMatchObject({
      text: "reply", usage: { input_tokens: 20, output_tokens: 10 },
    });
  });

  it("recognizes a retained session terminal without a global record or tombstone", () => {
    const { state, deps } = createDeps();
    state.bySession[KEY].settledRunIds = ["retained"];
    expect(isRunSettled("retained", deps)).toBe(true);
    expect(isRunSettled("unknown", deps)).toBe(false);
  });

  it.each(["both", "global", "session"] as const)("keeps late plan/usage events settled with %s terminal tracking", (tracking) => {
    const { state, deps } = createDeps();
    const event = { runId: "r-1", sessionId: "s-1", engine: "codex" };
    const refresh = vi.fn(async () => {});
    deps.refreshSessionUsage = refresh;
    handleEngineEvents([
      { ...event, seq: 3, kind: "done", data: { usage: { input_tokens: 20, output_tokens: 10 } } },
    ], deps);
    const reply = state.bySession[KEY].messages.at(-1);
    if (tracking === "global") state.bySession[KEY].settledRunIds = [];
    if (tracking === "session") settledRuns.clear();
    handleEngineEvents([
      { ...event, seq: 4, kind: "plan_review_settled", data: { planId: "late", revision: 1, status: "expired" } },
      { ...event, seq: 5, kind: "usage", genMs: 200, data: { input_tokens: 50, output_tokens: 40 } },
    ], deps);
    expect(state.bySession[KEY].turnUsage).toBeNull();
    expect(state.bySession[KEY].streaming).toBe(false);
    expect(state.bySession[KEY].messages.at(-1)).toBe(reply);
    expect(runRouting.has("r-1")).toBe(false);
    expect(refresh).toHaveBeenCalledWith(KEY);
    handleEngineEvents([{ ...event, seq: 6, kind: "turn_resumed", data: null }], deps);
    handleEngineEvents([
      { ...event, seq: 7, kind: "delta", data: "resumed" },
      { ...event, seq: 8, kind: "usage", genMs: 100, data: { input_tokens: 3, output_tokens: 5 } },
      { ...event, seq: 9, kind: "done", data: { usage: null } },
    ], deps);
    expect(state.bySession[KEY].messages.at(-1)).toMatchObject({
      text: "resumed", generationMs: 100, generationOutputTokens: 5,
      usage: { input_tokens: 3, output_tokens: 5 },
    });
    expect(reply).toMatchObject({ text: "hello world", usage: { output_tokens: 10 } });
  });

  it("keeps late events settled after both terminal registries evict the run, while explicit resume reopens it", () => {
    const oldRunId = "evicted-old-run";
    const { state, deps } = createDeps(false, oldRunId);
    const oldRun = { runId: oldRunId, sessionId: "s-1", engine: "codex" };
    runRouting.set(oldRunId, KEY);
    handleEngineEvents([{ ...oldRun, seq: 3, kind: "done", data: { usage: { input_tokens: 20, output_tokens: 10 } } }], deps);

    for (let index = 0; index < 300; index++) {
      const runId = `evicting-run-${index}`;
      runRouting.set(runId, KEY);
      handleEngineEvents([{
        runId, sessionId: "s-1", engine: "codex", seq: 3, kind: "done", data: { usage: null },
      }], deps);
    }
    expect(settledRuns.has(oldRunId)).toBe(false);
    expect(state.bySession[KEY].settledRunIds).not.toContain(oldRunId);
    expect(isRunSettled(oldRunId, deps)).toBe(true);

    const settledReply = state.bySession[KEY].messages.at(-1);
    const refreshSessionUsage = vi.fn(async () => {});
    deps.refreshSessionUsage = refreshSessionUsage;
    handleEngineEvents([
      { ...oldRun, seq: 4, kind: "usage", genMs: 900, data: { input_tokens: 90, output_tokens: 80 } },
      { ...oldRun, seq: 5, kind: "delta", data: "late reply" },
      { ...oldRun, seq: 6, kind: "plan_draft", data: { planId: "late-plan", text: "late plan" } },
      { ...oldRun, seq: 7, kind: "thinking", data: "late reasoning" },
    ], deps);
    expect(state.bySession[KEY].turnUsage).toBeNull();
    expect(state.bySession[KEY].messages.find((message) => message.role === "assistant")).toBe(settledReply);
    expect(state.bySession[KEY].messages.some((message) => message.live)).toBe(false);
    expect(state.bySession[KEY].streaming).toBe(false);
    expect(runRouting.has(oldRunId)).toBe(false);
    expect(hasRunGenerationMetrics(oldRunId)).toBe(false);
    expect(refreshSessionUsage).toHaveBeenCalledWith(KEY);

    handleEngineEvents([{ ...oldRun, seq: 8, kind: "turn_resumed", data: null }], deps);
    expect(runRouting.get(oldRunId)).toBe(KEY);
    expect(isRunSettled(oldRunId, deps)).toBe(false);
    expect(state.bySession[KEY].streaming).toBe(true);
    handleEngineEvents([
      { ...oldRun, seq: 9, kind: "delta", data: "resumed reply" },
      { ...oldRun, seq: 10, kind: "usage", genMs: 100, data: { input_tokens: 3, output_tokens: 5 } },
      { ...oldRun, seq: 11, kind: "done", data: { usage: null } },
    ], deps);
    expect(state.bySession[KEY].messages.at(-1)).toMatchObject({
      text: "resumed reply", generationMs: 100, generationOutputTokens: 5,
      usage: { input_tokens: 3, output_tokens: 5 },
    });
  });

  it("includes an explicitly zero-output span in the measured turn", () => {
    const { state, deps } = createDeps();
    const event = { runId: "r-1", sessionId: "s-1", engine: "codex" };
    handleEngineEvents([
      { ...event, seq: 3, kind: "usage", genMs: 800, data: { input_tokens: 20, output_tokens: 0 } },
      { ...event, seq: 4, kind: "message", data: { role: "tool", text: "search" } },
      { ...event, seq: 5, kind: "usage", genMs: 200, data: { input_tokens: 20, output_tokens: 40 } },
      { ...event, seq: 6, kind: "done", data: { usage: { output_tokens: 40 } } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant")!;
    expect(reply).toMatchObject({ generationMs: 1000, generationOutputTokens: 40 });
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported, reply.generationOutputTokens).tokensPerSecond).toBe(40);
  });

  it.each(["codex", "omp"])("handles incomplete step metrics using the %s aggregation contract", (engine) => {
    const { state, deps } = createDeps();
    const event = { runId: "r-1", sessionId: "s-1", engine };
    handleEngineEvents([
      { ...event, seq: 3, kind: "usage", genMs: 800, data: { input_tokens: 20, cache_read_input_tokens: 20 } },
      { ...event, seq: 4, kind: "message", data: { role: "tool", text: "search" } },
      { ...event, seq: 5, kind: "usage", genMs: 200, data: { input_tokens: 20, output_tokens: 40 } },
      { ...event, seq: 6, kind: "done", data: { usage: { input_tokens: 40, output_tokens: 40, cache_read_input_tokens: 40 } } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant")!;
    const performance = turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported, reply.generationOutputTokens);
    expect(performance.tokensPerSecond).toBe(engine === "omp" ? 40 : null);
    expect(performance.cacheHitPercent).toBe(engine === "omp" ? 50 : null);
  });

  it.each(["codex", "omp"])("hides %s speed when an input-only step also lacks timing", (engine) => {
    const { state, deps } = createDeps();
    const event = { runId: "r-1", sessionId: "s-1", engine };
    handleEngineEvents([
      { ...event, seq: 3, kind: "usage", data: { input_tokens: 20, cache_read_input_tokens: 20 } },
      { ...event, seq: 4, kind: "message", data: { role: "tool", text: "search" } },
      { ...event, seq: 5, kind: "usage", genMs: 200, data: { input_tokens: 20, output_tokens: 40 } },
      { ...event, seq: 6, kind: "done", data: { usage: { input_tokens: 40, output_tokens: 40, cache_read_input_tokens: 40 } } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant")!;
    expect(reply).not.toHaveProperty("generationMs");
    expect(reply).not.toHaveProperty("generationOutputTokens");
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported, reply.generationOutputTokens).tokensPerSecond).toBeNull();
  });

  it("shows the same 50 percent OpenCode cache badge live and after reload", () => {
    const { state, deps } = createDeps();
    const usage = { input_tokens: 40, output_tokens: 20, cache_read_input_tokens: 50, cache_creation_input_tokens: 10, total_tokens: 120 };
    handleEngineEvents([
      { runId: "r-1", sessionId: "s-1", engine: "opencode", seq: 3, kind: "usage", genMs: 200, data: usage },
      { runId: "r-1", sessionId: "s-1", engine: "opencode", seq: 4, kind: "done", data: { usage } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant")!;
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported).cacheHitPercent).toBe(50);
    expect(turnPerformance(usage, undefined).cacheHitPercent).toBe(50);
  });

  it.each(["codex", "omp"])("hides %s speed if a step lacks timing even with final output totals", (engine) => {
    const { state, deps } = createDeps();
    const event = { runId: "r-1", sessionId: "s-1", engine };
    handleEngineEvents([
      { ...event, seq: 3, kind: "usage", data: { input_tokens: 20, output_tokens: 40 } },
      { ...event, seq: 4, kind: "message", data: { role: "tool", text: "search" } },
      { ...event, seq: 5, kind: "usage", genMs: 200, data: { input_tokens: 20, output_tokens: 40 } },
      { ...event, seq: 6, kind: "done", data: { usage: { input_tokens: 40, output_tokens: 80 } } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant")!;
    expect(reply).not.toHaveProperty("generationMs");
    expect(reply).not.toHaveProperty("generationOutputTokens");
  });

  it("retains known cache tokens for billing while hiding a partial cache rate", () => {
    const { state, deps } = createDeps();
    const event = { runId: "r-1", sessionId: "s-1", engine: "codex" };
    handleEngineEvents([
      { ...event, seq: 3, kind: "usage", genMs: 100, data: { input_tokens: 80, output_tokens: 10, cache_read_input_tokens: 20 } },
      { ...event, seq: 4, kind: "usage", genMs: 100, data: { output_tokens: 10, cache_read_input_tokens: 30 } },
      { ...event, seq: 5, kind: "done", data: { usage: null } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant")!;
    expect(reply.usage).toMatchObject({ cache_read_input_tokens: 50 });
    expect(reply.cacheReadReported).toBe(false);
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported).cacheHitPercent).toBeNull();
  });

  it("does not borrow a step cache count for a larger authoritative turn total", () => {
    const { state, deps } = createDeps();
    handleEngineEvents([
      { runId: "r-1", sessionId: "s-1", engine: "omp", seq: 3, kind: "usage", genMs: 100, data: { input_tokens: 80, output_tokens: 10, cache_read_input_tokens: 20 } },
      { runId: "r-1", sessionId: "s-1", engine: "omp", seq: 4, kind: "done", genMs: 100, data: { usage: { input_tokens: 160, output_tokens: 20 } } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant")!;
    expect(reply.cacheReadReported).toBe(false);
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported).cacheHitPercent).toBeNull();
  });

  it("hides both metrics for a measured step with no counters", () => {
    const { state, deps } = createDeps();
    const event = { runId: "r-1", sessionId: "s-1", engine: "codex" };
    handleEngineEvents([
      { ...event, seq: 3, kind: "usage", genMs: 800, data: {} },
      { ...event, seq: 4, kind: "usage", genMs: 200, data: { input_tokens: 80, output_tokens: 40, cache_read_input_tokens: 20 } },
      { ...event, seq: 5, kind: "done", data: { usage: null } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant")!;
    expect(reply.cacheReadReported).toBe(false);
    expect(reply).not.toHaveProperty("generationMs");
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported).cacheHitPercent).toBeNull();
  });

  it("settles a late plan card without touching the earlier reply or restarting usage tracking", () => {
    const { state, deps } = createDeps();
    const event = { runId: "r-1", sessionId: "s-1", engine: "codex" };
    handleEngineEvents([
      { ...event, seq: 3, kind: "plan_draft", data: { planId: "late-plan", text: "plan" } },
      { ...event, seq: 4, kind: "done", data: { usage: { input_tokens: 20, output_tokens: 10 } } },
    ], deps);
    const reply = state.bySession[KEY].messages.find(m => m.role === "assistant");
    const revision = state.bySession[KEY].messages.find(m => m.planReview?.planId === "late-plan")!.planReview!.revision;
    handleEngineEvents([
      { ...event, seq: 5, kind: "plan_review_settled", data: { planId: "late-plan", revision, status: "expired" } },
      { ...event, seq: 6, kind: "usage", genMs: 100, data: { input_tokens: 50, output_tokens: 40 } },
    ], deps);
    expect(state.bySession[KEY].messages.find(m => m.planReview?.planId === "late-plan")?.planReview?.status).toBe("expired");
    expect(state.bySession[KEY].messages.find(m => m.role === "assistant")).toBe(reply);
    expect(state.bySession[KEY].streaming).toBe(false);
    expect(state.bySession[KEY].turnUsage).toBeNull();
    expect(runRouting.has("r-1")).toBe(false);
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
    settledRuns.set("r-1", { kind: "done" });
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

  it("keeps output and the authoritative total when the Codex cache exceeds inclusive input", () => {
    const { state, deps } = createDeps();
    const base = { runId: "r-1", sessionId: "s-1", engine: "codex" };
    const usage = { input_tokens: 300, output_tokens: 120, cached_input_tokens: 700, total_tokens: 420 };
    handleEngineEvents([
      { ...base, seq: 3, kind: "usage", genMs: 2400, data: usage },
      { ...base, seq: 4, kind: "done", data: { usage } },
    ], deps);
    const reply = state.bySession[KEY].messages.at(-1)!;
    expect(reply).toMatchObject({ generationMs: 2400, generationOutputTokens: 120, cacheReadReported: false });
    expect(turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported, reply.generationOutputTokens))
      .toMatchObject({ tokensPerSecond: 50, cacheHitPercent: null });
    expect(state.bySession[KEY].usage).toMatchObject({ total_tokens: 420 });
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
        { role: "assistant", text: "codex reply", ts: "4", seq: 2, live: true, runId: "codex-run" },
      ],
    };
    state.bySession[KEY] = {
      ...state.bySession[KEY],
      activeModel: "claude-sonnet",
      activeProvider: "claude-channel",
    };

    handleEngineEvents([
      { runId: "claude-run", sessionId: "s-1", engine: "claude", seq: 2, kind: "model", data: "claude-sonnet" },
      { runId: "codex-run", sessionId: "s-2", engine: "codex", seq: 2, kind: "model", data: "gpt-6.2-codex" },
      {
        runId: "claude-run", sessionId: "s-1", engine: "claude", seq: 3, kind: "usage",
        genMs: 900,
        data: { input_tokens: 100, output_tokens: 90, cache_read_input_tokens: 400 },
      },
      {
        runId: "codex-run", sessionId: "s-2", engine: "codex", seq: 3, kind: "usage",
        genMs: 2400,
        data: { input_tokens: 1000, output_tokens: 120, cached_input_tokens: 700 },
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
      usage: { input_tokens: 300, output_tokens: 120, cache_read_input_tokens: 700 },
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

  it.each([
    ["CCGUI_OPENCODE_RECEIPT_LOST: timeout", "chat.opencodeReceiptLost"],
    ["CCGUI_OPENCODE_STOP_UNCONFIRMED", "chat.opencodeStopUnconfirmed"],
  ] as const)("shows the OpenCode delivery outcome for %s", (data, key) => {
    const { state, deps } = createDeps();
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "opencode", seq: 2, kind: "error", data,
    }], deps);
    const message = i18n.t(key, { detail: "timeout" });
    expect(state.bySession[KEY]).toMatchObject({ streaming: false, error: message, deliveryUncertain: true });
    expect(deps.drainQueue).not.toHaveBeenCalled();
  });

  it.each([
    ["CCGUI_CODEX_PROVIDER_CHECK_FAILED", false, "Codex"],
    ["CCGUI_CODEX_PROVIDER_MISSING:custom", false, "custom"],
    ['CCGUI_CODEX_PROVIDER_CONFLICT:{"requiredProvider":"custom","providerId":"channel-12","modelProvider":"relay"}', true, "custom"],
  ] as const)("localizes the Codex provider error and parks further messages for %s", (data, canFork, detail) => {
    const { state, deps } = createDeps();
    state.bySession[KEY].queue = [{ id: "next", text: "later", images: [], queuedAt: 1 }];
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "codex", seq: 2, kind: "error", data,
    }], deps);
    const session = state.bySession[KEY];
    expect(session.error).toContain(detail);
    expect(session.error).not.toContain("CCGUI_CODEX");
    expect(notifications.notifyTurnError).toHaveBeenCalledWith(KEY, session.error);
    expect(session.codexProviderConflict?.channel).toEqual(canFork
      ? { providerId: "channel-12", modelProvider: "relay" } : undefined);
    expect(session.queue.map(item => item.id)).toEqual(["next"]);
    expect(deps.drainQueue).not.toHaveBeenCalled();
  });

  it("preserves the unconfirmed OpenCode stop during IPC without changing a newer send", () => {
    const { state, deps } = createDeps(true);
    const session = state.bySession[KEY];
    const event = {
      runId: "r-1", sessionId: "s-1", engine: "opencode", seq: 2, kind: "error" as const,
      data: "CCGUI_OPENCODE_STOP_UNCONFIRMED",
    };
    stoppingRuns.add("r-1");
    try {
      session.streaming = false;
      handleEngineEvents([event], deps);
      expect(state.bySession[KEY].error).toBe(i18n.t("chat.opencodeStopUnconfirmed"));
      state.bySession[KEY] = { ...session, streaming: true, interrupted: false, error: null };
      handleEngineEvents([event], deps);
      expect(state.bySession[KEY]).toMatchObject({ streaming: true, error: null });
      expect(deps.drainQueue).not.toHaveBeenCalled();
    } finally {
      stoppingRuns.delete("r-1");
    }
  });

  it("settles and localizes a failed OpenCode permission reply, preserving the cause", () => {
    const { state, deps } = createDeps();
    const detail = "HTTP 500";
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "opencode", seq: 2, kind: "error",
      data: "CCGUI_OPENCODE_PERMISSION_REPLY_FAILED: " + detail,
    }], deps);
    const message = i18n.t("chat.opencodePermissionReplyFailed", { detail });
    expect(message).toContain(detail);
    expect(state.bySession[KEY]).toMatchObject({ streaming: false, error: message });
    expect(notifications.notifyTurnError).toHaveBeenCalledWith(KEY, message);
  });

  it.each(["", ": expected read-only and on-request"])("explains a failed Codex manual handshake%s", (detail) => {
    const { state, deps } = createDeps();
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "codex", seq: 2, kind: "error",
      data: "CCGUI_CODEX_MANUAL_UNAVAILABLE" + detail,
    }], deps);
    const message = i18n.t("chat.codexManualUnavailable");
    expect(message).toContain("Codex");
    expect(state.bySession[KEY]).toMatchObject({ streaming: false, error: message });
    expect(notifications.notifyTurnError).toHaveBeenCalledWith(KEY, message);
  });

  it.each([
    ["CCGUI_CODEX_CLI_NOT_FOUND: program not found", "未检测到 Codex CLI"],
    ["failed to spawn codex app-server: permission denied", "permission denied"],
  ])("explains Codex launch errors (%s)", (data, expected) => {
    const { state, deps } = createDeps();
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "codex", seq: 2, kind: "error", data,
    }], deps);
    expect(state.bySession[KEY].error).toContain(expected);
    expect(state.bySession[KEY].error).toContain("CLI 管理");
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

  it("creates an idle first denial without marking the grant as an evicted plan history", () => {
    const { deps } = createDeps();
    deps.set(() => ({ bySession: {}, streamingByKey: {} }));
    handleEngineEvents([{
      runId: "r-1", sessionId: "s-1", engine: "claude", seq: 1,
      kind: "permission_denied", data: { tool: "Read", path: "/outside" },
    }], deps);
    const session = deps.get().bySession[KEY];
    expect(session.historyEvicted).toBeUndefined();
    expect(session.streaming).toBe(false);
    expect(session.messages).toMatchObject([{ seq: 1, role: "grant", path: "/outside" }]);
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

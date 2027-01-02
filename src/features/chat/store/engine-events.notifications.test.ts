import { describe, it, expect, vi, beforeEach } from "vitest";
import { handleEngineEvents, settledRuns, type EngineEventDeps } from "./engine-events";
import { ipc, type Message } from "@/lib/ipc";
import { selectActiveMonitorStatuses } from "../active-monitor";
import type { ChatStore } from "./types";
import { EMPTY_SESSION, runRouting, stoppingRuns } from "./stream";
import * as notifications from "@/lib/notifications";
import i18n from "@/lib/i18n";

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
  const citation = "<oai-mem-citation>\n<citation_entries>\nMEMORY.md:302-302|note=[installer binary verification]\n</citation_entries>\n<rollout_ids>\n4fea259a-1b05-4aea-9f78-bbf659fa6e9e\n</rollout_ids>\n</oai-mem-citation>";

  beforeEach(() => {
    vi.clearAllMocks();
    settledRuns.clear();
    runRouting.clear();
  });

  function createDeps(initialInterrupted = false, runId = "r-1") {
    runRouting.set(runId, KEY);
    const messages: Message[] = [
      { role: "user", text: "hi", ts: "1", seq: 1 },
      { role: "assistant", text: "hello world", ts: "2", seq: 2 },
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
    };
    const deps: EngineEventDeps = {
      set: (fn) => {
        const patch = typeof fn === "function" ? fn(state as unknown as ChatStore) : fn;
        Object.assign(state, patch);
        if (patch.bySession?.[KEY]) {
          state.bySession[KEY] = { ...state.bySession[KEY], ...patch.bySession[KEY] };
        }
      },
      get: () => state as unknown as ChatStore,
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

  it("removes Codex memory-citation metadata from the completion notification", () => {
    const { state, deps } = createDeps(false);
    state.bySession[KEY].messages = [
      { role: "user", text: "请修复", ts: "1", seq: 1 },
      { role: "assistant", text: `修复完成。\n\n${citation}`, ts: "2", seq: 2 },
    ];
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "codex", seq: 3, kind: "done", data: { usage: null } }],
      deps,
    );

    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "修复完成。\n\n", false);
  });

  it("uses the preceding answer in the same Codex turn when the last item is only a citation", () => {
    const { state, deps } = createDeps(false);
    state.bySession[KEY].messages = [
      { role: "user", text: "上一轮", ts: "1", seq: 1 },
      { role: "assistant", text: "上一轮答复", ts: "2", seq: 2 },
      { role: "user", text: "请修复", ts: "3", seq: 3 },
      { role: "assistant", text: "本轮答复", ts: "4", seq: 4 },
      { role: "assistant", text: citation, ts: "5", seq: 5 },
    ];
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "codex", seq: 6, kind: "done", data: { usage: null } }],
      deps,
    );

    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "本轮答复", false);
  });

  it("does not use a previous turn's answer when the Codex turn contains only a citation", () => {
    const { state, deps } = createDeps(false);
    state.bySession[KEY].messages = [
      { role: "user", text: "上一轮", ts: "1", seq: 1 },
      { role: "assistant", text: "上一轮答复", ts: "2", seq: 2 },
      { role: "user", text: "请修复", ts: "3", seq: 3 },
      { role: "assistant", text: citation, ts: "4", seq: 4 },
    ];
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "codex", seq: 5, kind: "done", data: { usage: null } }],
      deps,
    );

    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, "", false);
  });

  it("keeps other engines' memory-citation-shaped text in completion notifications", () => {
    const { state, deps } = createDeps(false);
    const text = `其他引擎答复。\n\n${citation}`;
    state.bySession[KEY].messages = [
      { role: "user", text: "请检查", ts: "1", seq: 1 },
      { role: "assistant", text, ts: "2", seq: 2 },
    ];
    handleEngineEvents(
      [{ runId: "r-1", sessionId: "s-1", engine: "claude", seq: 3, kind: "done", data: { usage: null } }],
      deps,
    );

    expect(notifications.notifyTurnComplete).toHaveBeenCalledWith(KEY, text, false);
  });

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

import { beforeEach, describe, expect, it, vi } from "vitest";
import { finishRunLifecycle, handleEngineEvents, settledRuns } from "./engine-events";
import { EMPTY_SESSION, routeRun, runRouting } from "./stream";
import {
  beginPromptSuggestionTurn,
  dismissPromptSuggestion,
  getPromptSuggestion,
  observePromptSuggestion,
  resetPromptSuggestions,
  setPromptSuggestionsEnabled,
} from "../prompt-suggestions";
import type { EngineEventPayload } from "@/lib/events";
import { ipc } from "@/lib/ipc";
vi.mock("@/lib/ipc", () => ({ ipc: { sendMessage: vi.fn(), rescanSessions: vi.fn(async () => {}) } }));

describe("预测旁路与聊天终态隔离", () => {
  beforeEach(() => { resetPromptSuggestions(); setPromptSuggestionsEnabled(true); settledRuns.clear(); runRouting.clear(); });
  it.each(["cancelled", "failed"] as const)("%s 收敛使建议失效，晚到完成和预测不能恢复", (status) => {
    const done: EngineEventPayload = { kind: "done", engine: "claude", runId: "r1", sessionId: "s1", seq: 1, data: {} };
    beginPromptSuggestionTurn("claude/s1", "r1");
    finishRunLifecycle("r1", status);
    observePromptSuggestion("claude/s1", done);
    const deps = { set: vi.fn(), get: vi.fn(), drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn() };
    handleEngineEvents([{ ...done, kind: "prompt_suggestion", seq: 2, data: { text: "不能复活的建议" } }], deps as never);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
    expect(deps.set).not.toHaveBeenCalled();
    expect(deps.get).not.toHaveBeenCalled();
  });
  it.each(["cancelled", "failed"] as const)("%s 收敛同时清除已经显示的建议", (status) => {
    const done: EngineEventPayload = { kind: "done", engine: "claude", runId: "r1", sessionId: "s1", seq: 1, data: {} };
    beginPromptSuggestionTurn("claude/s1", "r1");
    observePromptSuggestion("claude/s1", done);
    const prediction: EngineEventPayload = { ...done, kind: "prompt_suggestion", data: { text: "已有建议" } };
    observePromptSuggestion("claude/s1", prediction);
    expect(getPromptSuggestion("claude/s1")).toBe("已有建议");
    finishRunLifecycle("r1", status);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
    observePromptSuggestion("claude/s1", done);
    observePromptSuggestion("claude/s1", prediction);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
  it("旧回合取消不能清除新回合的建议", () => {
    beginPromptSuggestionTurn("claude/s1", "r1");
    beginPromptSuggestionTurn("claude/s1", "r2");
    const done: EngineEventPayload = { kind: "done", engine: "claude", runId: "r2", sessionId: "s1", seq: 1, data: {} };
    observePromptSuggestion("claude/s1", done);
    observePromptSuggestion("claude/s1", { ...done, kind: "prompt_suggestion", data: { text: "新回合的建议" } });
    finishRunLifecycle("r1", "cancelled");
    expect(getPromptSuggestion("claude/s1")).toBe("新回合的建议");
  });
  it("Done 后仍接收预测，但不修改消息、流式状态或触发队列", () => {
    const done: EngineEventPayload = { kind: "done", engine: "claude", runId: "r1", sessionId: "s1", seq: 1, data: {} };
    beginPromptSuggestionTurn("claude/s1", "r1");
    observePromptSuggestion("claude/s1", done);
    const terminal = { kind: "done" as const, evictedKey: "claude/s1" };
    settledRuns.set("r1", terminal);
    const deps = { set: vi.fn(), get: vi.fn(), drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn() };
    handleEngineEvents([{ ...done, kind: "prompt_suggestion", seq: 2, data: { text: "继续运行测试" } }], deps as never);
    expect(getPromptSuggestion("claude/s1")).toBe("继续运行测试");
    expect(deps.set).not.toHaveBeenCalled();
    expect(deps.get).not.toHaveBeenCalled();
    expect(deps.drainQueue).not.toHaveBeenCalled();
    expect(settledRuns.get("r1")).toBe(terminal);
  });
  it.each(["session 前", "session 与 launch 之间"])("新会话在 %s 输入时，保留用户已忽略状态", (when) => {
    beginPromptSuggestionTurn("new:codex:/ws", "r-new");
    if (when === "session 前") dismissPromptSuggestion("new:codex:/ws");
    routeRun("r-new", "new:codex:/ws");
    const state = {
      bySession: { "new:codex:/ws": { ...EMPTY_SESSION } },
      createdSessionKeys: { "codex/t1": true },
      streamingByKey: {},
      retryingByKey: {},
      openTabs: [],
      archivedSessionKeys: {},
    };
    const deps = {
      set: vi.fn(),
      get: vi.fn(() => state),
      drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(),
      upsertSessionMeta: vi.fn(),
    };
    handleEngineEvents(
      [{ kind: "session", engine: "codex", runId: "r-new", sessionId: "t1", seq: 0, data: "t1" }],
      deps as never,
    );
    expect(runRouting.get("r-new")).toBe("codex/t1");
    if (when === "session 与 launch 之间") dismissPromptSuggestion("codex/t1");
    handleEngineEvents(
      [{ kind: "launch", engine: "codex", runId: "r-new", sessionId: "t1", seq: 1, data: { model: "gpt-5" } }],
      deps as never,
    );
    observePromptSuggestion("codex/t1", { kind: "done", engine: "codex", runId: "r-new", sessionId: "t1", seq: 2, data: {} });
    handleEngineEvents(
      [{ kind: "prompt_suggestion", engine: "codex", runId: "r-new", sessionId: "t1", seq: 3, data: { text: "不应复活" } }],
      deps as never,
    );
    expect(getPromptSuggestion("codex/t1")).toBeNull();
  });
  it.each([false, true])("另一端无 launch 的新回合取代旧建议，重复事件保留忽略状态 (%s)", (dismiss) => {
    const key = "codex/s1";
    const delta: EngineEventPayload = { engine: "codex", sessionId: "s1", runId: "remote", kind: "delta", seq: 1, data: "hi" };
    beginPromptSuggestionTurn(key, "old");
    observePromptSuggestion(key, { ...delta, runId: "old", kind: "done" });
    observePromptSuggestion(key, { ...delta, runId: "old", kind: "prompt_suggestion", data: { text: "旧建议" } });
    expect(getPromptSuggestion(key)).toBe("旧建议");
    const state = {
      bySession: { [key]: { ...EMPTY_SESSION } }, models: {}, efforts: {}, providers: {},
      streamingByKey: {}, retryingByKey: {}, openTabs: [], archivedSessionKeys: {},
    };
    const deps = { set: vi.fn(), get: () => state, drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn() };
    handleEngineEvents([delta], deps as never);
    expect(getPromptSuggestion(key)).toBeNull();
    if (dismiss) dismissPromptSuggestion(key);
    handleEngineEvents([
      delta,
      { ...delta, kind: "done", seq: 2, data: {} },
      { ...delta, kind: "prompt_suggestion", seq: 3, data: { text: "新建议" } },
    ], deps as never);
    expect(getPromptSuggestion(key)).toBe(dismiss ? null : "新建议");
  });
  it.each(["claude", "codex"])("%s 同样的聊天内容保留手动和插件来源", async (engine) => {
    const { useChatStore } = await import("../store");
    const original = useChatStore.getState();
    try {
      for (const source of ["user", "plugin"] as const) {
        useChatStore.setState({ activeEngine: engine, active: null, openTabs: [] });
        useChatStore.getState().startNewChat("/ws");
        const runId = `r-${engine}-${source}`;
        vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: null });
        await useChatStore.getState().send("hi", [], source === "plugin" ? { sendSource: source } : undefined);
        expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ engine, sendSource: source }));
        finishRunLifecycle(runId, "completed");
      }
    } finally {
      useChatStore.setState(original, true);
    }
  });
  it.each(["compact", "user"] as const)("排队消息出队后保留发送来源 %s", async (source) => {
    const { useChatStore } = await import("../store");
    const original = useChatStore.getState();
    const tab = { engine: "claude", sessionId: "queue", workspacePath: "/ws" };
    const key = "claude/queue";
    const runId = "queued-" + source;
    try {
      useChatStore.setState({ active: tab, openTabs: [tab], refreshSessionUsage: vi.fn() });
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: tab.sessionId });
      original.queueMessage("/compact", [], { sendSource: source });
      const queued = useChatStore.getState().bySession[key].queue[0];
      await original.sendQueuedNow(queued.id, key);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenLastCalledWith(
        expect.objectContaining({ sessionId: tab.sessionId, prompt: "/compact", sendSource: source }),
      ));
    } finally {
      finishRunLifecycle(runId, "completed");
      useChatStore.setState(original, true);
    }
  });

  it("插件发送因会话忙被拒绝时不替换用户回合", async () => {
    const { useChatStore } = await import("../store");
    const original = useChatStore.getState();
    const tab = { engine: "claude", sessionId: "s1", workspacePath: "/ws" };
    const key = "claude/s1";
    try {
      useChatStore.setState({ active: tab, streamingByKey: { [key]: true } });
      beginPromptSuggestionTurn(key, "user-run");
      await expect(useChatStore.getState().send("hi", [], { sendSource: "plugin", onStarted: vi.fn() }))
        .rejects.toThrow("session_busy");
      const event = { ...tab, runId: "user-run", seq: 1, data: { text: "继续" } };
      observePromptSuggestion(key, { ...event, kind: "done" });
      observePromptSuggestion(key, { ...event, kind: "prompt_suggestion" });
      expect(getPromptSuggestion(key)).toBe("继续");
    } finally {
      useChatStore.setState(original, true);
    }
  });
  describe.each(["claude", "codex"])("%s 发送中的 launch", (engine) => {
    it.each([true, false])("编辑后不恢复建议，launch 早于回执 (%s)", async (early) => {
      const { useChatStore } = await import("../store");
      const original = useChatStore.getState();
      const tab = { engine, sessionId: "launch-test", workspacePath: "/ws" };
      const key = engine + "/launch-test";
      const started = Promise.withResolvers<string>();
      const receipt = Promise.withResolvers<{ runId: string; sessionId: string }>();
      vi.mocked(ipc.sendMessage).mockImplementationOnce((request) => {
        started.resolve(request.runId!);
        return receipt.promise;
      });
      const deps = {
        set: useChatStore.setState, get: useChatStore.getState, drainQueue: vi.fn(),
        markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
      };
      try {
        useChatStore.setState({ activeEngine: engine, active: tab, openTabs: [tab], refreshSessionUsage: vi.fn() });
        const sending = useChatStore.getState().send("hi", []);
        const runId = await started.promise;
        dismissPromptSuggestion(key);
        const event = { engine, runId, sessionId: tab.sessionId };
        const launch = () => handleEngineEvents([
          { ...event, kind: "launch", seq: 1, data: { model: "test" } },
        ], deps as never);
        if (early) launch();
        receipt.resolve({ runId, sessionId: tab.sessionId });
        await sending;
        if (!early) launch();
        handleEngineEvents([
          { ...event, kind: "done", seq: 2, data: {} },
          { ...event, kind: "prompt_suggestion", seq: 3, data: { text: "已忽略" } },
        ], deps as never);
        expect(getPromptSuggestion(key)).toBeNull();
      } finally {
        useChatStore.setState(original, true);
      }
    });
  });

  it.each(["草稿", "图片", "已有草稿", "已有图片"])("未挂载输入框时清空%s也会使本轮建议失效", async (kind) => {
    const { useChatStore } = await import("../store");
    const original = useChatStore.getState();
    const key = "claude/s1";
    try {
      const setContent = (filled: boolean) => {
        if (kind.endsWith("草稿")) original.setDraft(key, filled ? "prefill" : "");
        else original.setComposerAttachments(key, filled ? { images: ["img.png"], previews: {}, error: null } : null);
      };
      if (kind.startsWith("已有")) setContent(true);
      beginPromptSuggestionTurn(key, "draft-run");
      if (!kind.startsWith("已有")) setContent(true);
      setContent(false);
      const event = { engine: "claude", sessionId: "s1", runId: "draft-run", seq: 1, data: { text: "旧建议" } };
      observePromptSuggestion(key, { ...event, kind: "done" });
      observePromptSuggestion(key, { ...event, kind: "prompt_suggestion" });
      expect(getPromptSuggestion(key)).toBeNull();
    } finally {
      useChatStore.setState(original, true);
    }
  });

  it.each([true, false])("回执确认不同的 runId 时按序回放已缓存的完成和预测，已忽略 (%s)", async (dismiss) => {
    const { useChatStore } = await import("../store");
    const original = useChatStore.getState();
    const tab = { engine: "codex", sessionId: "early", workspacePath: "/ws" };
    const key = "codex/early";
    const event = { ...tab, runId: "foreign-id-" + dismiss };
    const deps = {
      set: useChatStore.setState, get: useChatStore.getState, drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
    };
    try {
      useChatStore.setState({ active: tab, openTabs: [tab], refreshSessionUsage: vi.fn() });
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        if (dismiss) dismissPromptSuggestion(key);
        handleEngineEvents([
          { ...event, kind: "launch", seq: 1, data: { model: "test" } },
          { ...event, kind: "done", seq: 2, data: {} },
          { ...event, kind: "prompt_suggestion", seq: 3, data: { text: "继续" } },
        ], deps as never);
        return event;
      });
      await useChatStore.getState().send("hi", []);
      expect(getPromptSuggestion(key)).toBe(dismiss ? null : "继续");
    } finally {
      useChatStore.setState(original, true);
    }
  });

  it("等待 beforeTurn 时编辑再清空，发送回执不恢复建议", async () => {
    const { useChatStore } = await import("../store");
    const original = useChatStore.getState();
    const receipt = { runId: "r-hook", sessionId: "s-hook" };
    try {
      useChatStore.setState({ activeEngine: "claude", active: null, openTabs: [] });
      useChatStore.getState().startNewChat("/ws");
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce(receipt);
      const sending = useChatStore.getState().send("hi", []);
      expect(useChatStore.getState().streamingByKey["new:claude:/ws"]).toBe(true);
      dismissPromptSuggestion("new:claude:/ws");
      await sending;
      const done: EngineEventPayload = { ...receipt, kind: "done", engine: "claude", seq: 1, data: {} };
      observePromptSuggestion("claude/s-hook", done);
      observePromptSuggestion("claude/s-hook", { ...done, kind: "prompt_suggestion", data: { text: "不应复活" } });
      expect(getPromptSuggestion("claude/s-hook")).toBeNull();
    } finally {
      finishRunLifecycle(receipt.runId, "cancelled");
      useChatStore.setState(original, true);
    }
  });
  it("发送回执先给出原生 id 时，下一条事件到达前的编辑也能忽略建议", async () => {
    const { useChatStore } = await import("../store");
    const original = useChatStore.getState();
    const receipt = { runId: "r-receipt", sessionId: "s-receipt" };
    try {
      useChatStore.setState({ activeEngine: "claude", active: null, openTabs: [] });
      useChatStore.getState().startNewChat("/ws");
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce(receipt);
      await useChatStore.getState().send("hi", []);
      expect(useChatStore.getState().active?.sessionId).toBe(receipt.sessionId);
      const key = "claude/s-receipt";
      dismissPromptSuggestion(key);
      const done: EngineEventPayload = { ...receipt, kind: "done", engine: "claude", seq: 1, data: {} };
      observePromptSuggestion(key, done);
      observePromptSuggestion(key, { ...done, kind: "prompt_suggestion", data: { text: "不应复活" } });
      expect(getPromptSuggestion(key)).toBeNull();
    } finally {
      finishRunLifecycle(receipt.runId, "cancelled");
      useChatStore.setState(original, true);
    }
  });
  it("settledRuns 为 error 时忽略晚到预测；done 删除路由且无 sessionId 时仍按 runId 命中", () => {
    beginPromptSuggestionTurn("claude/s-err", "r-err");
    observePromptSuggestion("claude/s-err", { kind: "done", engine: "claude", runId: "r-err", sessionId: "s-err", seq: 1, data: {} });
    settledRuns.set("r-err", { kind: "error" });
    const deps = { set: vi.fn(), get: vi.fn(), drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn() };
    handleEngineEvents(
      [{ kind: "prompt_suggestion", engine: "claude", runId: "r-err", sessionId: "s-err", seq: 2, data: { text: "错误终态不展示" } }],
      deps as never,
    );
    expect(getPromptSuggestion("claude/s-err")).toBeNull();

    beginPromptSuggestionTurn("claude/s-ok", "r-ok");
    observePromptSuggestion("claude/s-ok", { kind: "done", engine: "claude", runId: "r-ok", sessionId: "s-ok", seq: 1, data: {} });
    settledRuns.set("r-ok", { kind: "done" });
    handleEngineEvents(
      [{ kind: "prompt_suggestion", engine: "claude", runId: "r-ok", sessionId: null, seq: 2, data: { text: "无 sessionId 也可命中" } }],
      deps as never,
    );
    expect(getPromptSuggestion("claude/s-ok")).toBe("无 sessionId 也可命中");
  });
  it("turn_resumed 缺少 sessionId 时仍通过 reopenSettledRun 解析键", () => {
    beginPromptSuggestionTurn("claude/s-bg", "r-bg");
    settledRuns.set("r-bg", { kind: "done" });
    const state = {
      bySession: { "claude/s-bg": { ...EMPTY_SESSION, settledRunIds: ["r-bg"] } },
      streamingByKey: {},
      archivedSessionKeys: {},
    };
    const deps = {
      set: vi.fn(),
      get: vi.fn(() => state),
      drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(),
      upsertSessionMeta: vi.fn(),
    };
    handleEngineEvents(
      [{ kind: "turn_resumed", engine: "claude", runId: "r-bg", sessionId: null, seq: 2, data: null }],
      deps as never,
    );
    observePromptSuggestion("claude/s-bg", { kind: "done", engine: "claude", runId: "r-bg", sessionId: "s-bg", seq: 3, data: {} });
    observePromptSuggestion("claude/s-bg", { kind: "prompt_suggestion", engine: "claude", runId: "r-bg", sessionId: "s-bg", seq: 4, data: { text: "续回合新建议" } });
    expect(getPromptSuggestion("claude/s-bg")).toBe("续回合新建议");
  });
  it.each(["恢复前", "恢复后"])("同一 runId 的 turn_resumed 保留用户%s已经做出的忽略", (when) => {
    settledRuns.clear();
    runRouting.clear();
    beginPromptSuggestionTurn("claude/s-bg", "r-bg");
    if (when === "恢复前") dismissPromptSuggestion("claude/s-bg");
    settledRuns.set("r-bg", { kind: "done" });
    const state = {
      bySession: { "claude/s-bg": { ...EMPTY_SESSION, settledRunIds: ["r-bg"] } },
      streamingByKey: {},
      archivedSessionKeys: {},
    };
    const deps = {
      set: vi.fn(),
      get: vi.fn(() => state),
      drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(),
      upsertSessionMeta: vi.fn(),
    };
    const resumed = { kind: "turn_resumed" as const, engine: "claude", runId: "r-bg", sessionId: "s-bg", seq: 2, data: null };
    handleEngineEvents([resumed], deps as never);
    if (when === "恢复后") {
      dismissPromptSuggestion("claude/s-bg");
      handleEngineEvents([resumed], deps as never);
    }
    observePromptSuggestion("claude/s-bg", { kind: "done", engine: "claude", runId: "r-bg", sessionId: "s-bg", seq: 3, data: {} });
    observePromptSuggestion("claude/s-bg", { kind: "prompt_suggestion", engine: "claude", runId: "r-bg", sessionId: "s-bg", seq: 4, data: { text: "不应重现" } });
    expect(getPromptSuggestion("claude/s-bg")).toBeNull();
  });
});

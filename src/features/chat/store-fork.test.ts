import { settledRuns } from "./store/engine-events";
import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { clearSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type ForkPlan, type SessionMeta } from "@/lib/ipc";
import { pluginBus, resetPluginBusForTests, SESSION_ACTIVATED_TOPIC } from "@/features/plugins/runtime/events";
import { useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import { startPluginChatRun, interruptPluginChatRun } from "@/features/plugins/runtime/session-run-bridge";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";

describe("forkSession", () => {
  const SRC = "11111111-2222-4333-8444-555555555555";

  it("appends a new tab and activates it, keeping the source tab", async () => {
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      activeEngine: "claude",
      // 分支标题的来源：会话目录里的这条（`customTitle` 优先）。
      sessions: [
        {
          engine: "claude",
          sessionId: SRC,
          workspacePath: WS,
          title: "甲会话",
        } as never,
      ],
      bySession: {},
    });

    await useChatStore.getState().forkSession("claude", SRC, WS);

    const s = useChatStore.getState();
    // 原会话仍在（不能被替换掉，否则用户回不去）。
    expect(s.openTabs.some((t) => t.sessionId === SRC)).toBe(true);
    // 新分支页签真的加进来了，并且是当前激活项。
    expect(s.openTabs).toHaveLength(2);
    const forkTab = s.openTabs.find((t) => t.sessionId === "target-session");
    expect(forkTab).toBeDefined();
    expect(s.active?.sessionId).toBe("target-session");
    // 标题由后端生成（`<来源标题> (fork #N)`），前端不再传标题，也无需自己查重。
    expect(ipc.forkSession).toHaveBeenCalledWith("claude", SRC, null);
    expect(s.actionError).toBeFalsy();
  });

  it("opens the branch in the workspace the backend reports, not blindly the source's", async () => {
    // 后端可能把分支落在**另一个**工作区（Claude 按"源转录本所在目录"找文件）。
    // 这个字段一旦被前端忽略，页签会指向源会话的工作区，而转录本在别处——用户看到
    // 的分支就是空的历史。默认 mock 不返回 `workspacePath`，所以只覆盖了回退分支；
    // 这里显式覆盖"后端给了不同工作区"的那条路。
    vi.mocked(ipc.forkSession).mockResolvedValueOnce({
      sourceSessionId: SRC,
      sourceEngine: "claude",
      targetSessionId: "target-elsewhere",
      workspacePath: "D:/some/other/workspace",
      atTip: false,
      keepRecords: 6,
      sourceTitle: "甲会话",
    });
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      activeEngine: "claude",
      sessions: [
        { engine: "claude", sessionId: SRC, workspacePath: WS, title: "甲会话" } as never,
      ],
      bySession: {},
    });

    await useChatStore.getState().forkSession("claude", SRC, WS);

    const s = useChatStore.getState();
    const forkTab = s.openTabs.find((t) => t.sessionId === "target-elsewhere");
    expect(forkTab?.workspacePath).toBe("D:/some/other/workspace");
    expect(s.active?.workspacePath).toBe("D:/some/other/workspace");
  });

  it("reports a fork failure with the fork-specific message", async () => {
    vi.mocked(ipc.forkSession).mockRejectedValueOnce(new Error("boom"));
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      actionError: null,
    });

    await useChatStore.getState().forkSession("claude", SRC, WS);

    const s = useChatStore.getState();
    // 失败要说清是"创建分支"失败，而不是丢一句原始错误。
    expect(s.actionError).toContain("boom");
    expect(s.actionError).not.toBe("boom");
    // 失败不动原会话、不加页签。
    expect(s.openTabs).toHaveLength(1);
    expect(s.active?.sessionId).toBe(SRC);
  });

  it("does not report a fork failure when only reading the branch history fails", async () => {
    // 分叉本身已经成功（分支文件 + sessions 行都落地了），只有后续"把历史读进
    // 时间线"失败。这时报「创建分支失败」会让用户以为白点了一次，而分支其实
    // 已经存在、页签也开好了。
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      actionError: null,
      bySession: {},
      forkingByKey: {},
    });
    const selectSpy = vi
      .spyOn(useChatStore.getState(), "selectSession")
      .mockRejectedValueOnce(new Error("read failed"));
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});

    await useChatStore.getState().forkSession("claude", SRC, WS);

    const s = useChatStore.getState();
    expect(s.actionError).toBeFalsy();
    // 分支页签已经在了 —— 证明分叉确实成功。
    expect(s.openTabs.some((t) => t.sessionId === "target-session")).toBe(true);
    // 防重入标记也要清掉，否则入口永远停在"进行中"。
    expect(s.forkingByKey[`claude/${SRC}`]).toBeUndefined();
    selectSpy.mockRestore();
    errorSpy.mockRestore();
  });

  it("ignores a second fork of the same session while the first is in flight", async () => {
    vi.mocked(ipc.forkSession).mockClear();
    let releaseFork!: (plan: ForkPlan) => void;
    vi.mocked(ipc.forkSession).mockImplementationOnce(
      () =>
        new Promise<ForkPlan>((resolve) => {
          releaseFork = resolve;
        }),
    );
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      bySession: {},
      forkingByKey: {},
    });

    const first = useChatStore.getState().forkSession("claude", SRC, WS);
    const second = useChatStore.getState().forkSession("claude", SRC, WS);

    // 防重入：双击不该建出两个分支（后端各自分配标题编号，用户拿到两条看起来
    // 一样的会话）。第二次点击直接丢弃。
    expect(ipc.forkSession).toHaveBeenCalledTimes(1);
    // 在飞期间入口显示"进行中"（按钮据此置灰）。
    expect(useChatStore.getState().forkingByKey[`claude/${SRC}`]).toBe(true);

    releaseFork({
      sourceSessionId: SRC,
      sourceEngine: "claude",
      targetSessionId: "target-session",
      atTip: true,
      sourceTitle: "甲会话",
    });
    await Promise.all([first, second]);

    expect(useChatStore.getState().forkingByKey[`claude/${SRC}`]).toBeUndefined();
    expect(useChatStore.getState().openTabs).toHaveLength(2);
  });

  it("clears the in-flight mark when the fork fails", async () => {
    vi.mocked(ipc.forkSession).mockClear();
    vi.mocked(ipc.forkSession).mockRejectedValueOnce(new Error("boom"));
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      forkingByKey: {},
    });

    await useChatStore.getState().forkSession("claude", SRC, WS);

    // 失败也要解锁，否则入口会永远停在"进行中"。
    expect(useChatStore.getState().forkingByKey[`claude/${SRC}`]).toBeUndefined();
  });

  it("announces the new session to plugins exactly once", async () => {
    // 该主题是**保留**主题：晚订阅者会先收到上一次的值（回声），先清干净再订阅，
    // 否则数到的是上一条测试留下的那一次。
    resetPluginBusForTests();
    const seen: { engine: string | null; sessionId: string | null }[] = [];
    const dispose = pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) =>
      seen.push(data as { engine: string | null; sessionId: string | null }),
    );
    try {
      useChatStore.setState({
        openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
        active: { engine: "claude", sessionId: SRC, workspacePath: WS },
        forkingByKey: {},
      });

      await useChatStore.getState().forkSession("claude", SRC, WS);

      // selectSession 每次都广播；forkSession 里再补发一次就是同一件事说两遍。
      expect(seen.filter((event) => event.sessionId === "target-session")).toHaveLength(1);
    } finally {
      dispose();
      resetPluginBusForTests();
    }
  });
});

describe("插件续接原生会话", () => {
  const target: SessionMeta = {
    engine: "claude", sessionId: "plugin-resume", workspacePath: WS,
    filePath: "/tmp/plugin-resume.jsonl", fileSize: 10, fileMtimeMs: 1,
    title: "续接会话", preview: "", createdAt: 1, updatedAt: 1,
    messageCount: 0, pinned: false, customTitle: null,
  };
  const key = "claude/plugin-resume";
  const def = { engine: target.engine, sessionId: target.sessionId, workspacePath: WS, prompt: "继续任务" };

  beforeEach(() => {
    resetStore();
    usePluginHubStore.getState().close();
    usePluginTabsStore.setState({ tabs: [], activeId: null });
    vi.mocked(ipc.loadSessionPage).mockReset();
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });
    vi.mocked(ipc.listPlanReviews).mockResolvedValue([]);
    vi.mocked(ipc.sendMessage).mockResolvedValue({ runId: "resume-integration", sessionId: target.sessionId });
    useChatStore.setState({ sessions: [target] });
  });

  it("宿主冲突不污染用户草稿", async () => {
    useChatStore.getState().setDraft(key, "个人草稿");
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
    await expect(startPluginChatRun("host-conflict", def)).rejects.toThrow("CCGUI_FOLLOWUP_CHANGED");
    expect(useChatStore.getState().drafts[key]).toBe("个人草稿");
    expect(useChatStore.getState().bySession[key].messages).toEqual([]);
  });

  it.each(["done", "error"] as const)("插件在回执前收到 %s 仍只结算一次", async kind => {
    const seen: string[] = [];
    const dispose = pluginBus.on("plugin-run://early-host", e => seen.push((e as {kind:string}).kind));
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({runId}) => {
        handleEngineEvents([{ ...def, runId: runId!, seq: 1, kind, data: kind === "done" ? {} : "early failure" }], engineDeps());
        return {runId: runId!, sessionId: target.sessionId};
      });
      await startPluginChatRun("early-host", def);
      expect(seen).toEqual(["started", kind]);
    } finally {
      dispose();
    }
  });

  it.each(["插件中心", "插件页签"])("从%s续接时显示聊天并保留历史", async (surface) => {
    if (surface === "插件中心") usePluginHubStore.getState().openHub();
    else usePluginTabsStore.getState().openTab("plugin:board");
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({
      messages: [{ seq: 1, role: "assistant", text: "已有回复", ts: null }], nextBefore: null, subagentHistory: [],
    });

    await startPluginChatRun("board", def);

    expect(usePluginHubStore.getState().active).toBe(false);
    expect(usePluginTabsStore.getState().activeId).toBeNull();
    expect(useChatStore.getState().active).toMatchObject({ engine: def.engine, sessionId: def.sessionId, workspacePath: WS });
    expect(useChatStore.getState().bySession[key].messages.map((message) => message.text)).toEqual(["已有回复", def.prompt]);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ sessionId: target.sessionId }));
    await interruptPluginChatRun("board", def);
  });

  it("历史读取失败后可重试，成功加载空历史会清除旧错误", async () => {
    vi.mocked(ipc.loadSessionPage).mockRejectedValueOnce(new Error("读取失败"));
    await expect(startPluginChatRun("board", def)).rejects.toThrow("session_load_failed");
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[key].error).toContain("读取失败");

    await expect(startPluginChatRun("board", def)).resolves.toMatchObject({ sessionId: target.sessionId });
    expect(useChatStore.getState().bySession[key].error).toBeNull();
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    await interruptPluginChatRun("board", def);
  });

  it("续接沿用用户在该会话中切换的模型", async () => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({
      messages: [{ seq: 1, role: "assistant", text: "已有回复", ts: null, model: "old-model" }],
      nextBefore: null,
      subagentHistory: [],
    });
    await useChatStore.getState().selectSession(target.engine, target.sessionId, WS);
    await useChatStore.getState().setModel(target.engine, "picked-model");

    await startPluginChatRun("board", { ...def, model: "plugin-override" });

    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ model: "picked-model" }));
    await interruptPluginChatRun("board", def);
  });

  it("引擎回执未返回会话 ID 时仍保留续接身份与停止权限", async () => {
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "resume-no-id", sessionId: null });
    await expect(startPluginChatRun("board", def)).resolves.toEqual({ runId: "resume-no-id", sessionId: target.sessionId });
    await interruptPluginChatRun("board", def);
    expect(ipc.interruptSession).toHaveBeenCalledWith(target.sessionId);
  });

  it("已有历史加载尚未完成时拒绝发送，不提前追加消息", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.loadSessionPage>>>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const loading = useChatStore.getState().selectSession(target.engine, target.sessionId, WS);
    await expect(startPluginChatRun("board", def)).rejects.toThrow("session_busy");
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    pending.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
    await loading;
  });

  it("不传 sessionId 停止时只停插件自己的续接轮次，不碰用户的新聊天", async () => {
    const pendingKey = `new:${target.engine}:${WS}`;
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "user-new-chat", sessionId: null });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().send("用户自己的新聊天", []);
    expect(useChatStore.getState().streamingByKey[pendingKey]).toBe(true);

    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "plugin-resume-run", sessionId: target.sessionId });
    await startPluginChatRun("stop-probe", def);
    vi.mocked(ipc.interruptSession).mockClear();

    await interruptPluginChatRun("stop-probe", { engine: def.engine, workspacePath: WS });

    expect(ipc.interruptSession).not.toHaveBeenCalledWith("user-new-chat");
    expect(useChatStore.getState().streamingByKey[pendingKey]).toBe(true);
    expect(ipc.interruptSession).toHaveBeenCalledWith(target.sessionId);
    expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
  });

  it("续接时模型、渠道和推理强度都沿用会话自己的，忽略本轮覆盖", async () => {
    useChatStore.setState({
      sessions: [{ ...target, model: "session-model", provider: "session-channel", effort: "low" }],
    });
    vi.mocked(ipc.rememberSessionModel).mockClear();

    await startPluginChatRun("override-probe", {
      ...def, model: "plugin-model", providerId: "plugin-channel", effort: "high",
    });

    expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ model: "session-model", providerId: "session-channel", effort: "low" }),
    );
    expect(ipc.rememberSessionModel).not.toHaveBeenCalledWith(target.engine, target.sessionId, "plugin-model");
  });

  it("不传 sessionId 连续新建时，第二轮不因第一轮尚未拿到原生 id 被拒绝", async () => {
    vi.mocked(ipc.sendMessage)
      .mockResolvedValueOnce({ runId: "new-a", sessionId: null })
      .mockResolvedValueOnce({ runId: "new-b", sessionId: null });
    const newRun = { engine: def.engine, workspacePath: WS, prompt: "新任务" };

    await startPluginChatRun("new-run-probe", newRun);
    await expect(startPluginChatRun("new-run-probe", newRun)).resolves.toMatchObject({ runId: "new-b" });
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
  });

  it("send 层的忙碌检查对续接仍然生效", async () => {
    useChatStore.setState({ streamingByKey: { [key]: true } });
    await expect(
      useChatStore.getState().send("继续", [], { onStarted: () => {} }, {
        engine: target.engine, sessionId: target.sessionId, workspacePath: WS,
      }),
    ).rejects.toThrow("session_busy");
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it.each([true, false])("待发键共享时只停止插件轮次（终态早于回执：%s）", async (early) => {
    const pendingKey = `new:${target.engine}:${WS}`;
    vi.mocked(ipc.sendMessage)
      .mockResolvedValueOnce({ runId: "user-pending-run", sessionId: null })
      .mockResolvedValueOnce({ runId: "plugin-pending-run", sessionId: null });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().send("用户的新聊天", []);
    const scope = { engine: target.engine, workspacePath: WS };
    await startPluginChatRun("pending-owner", { ...scope, prompt: "插件的新聊天" });

    const ack = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(ack.promise);
    const stop = interruptPluginChatRun("pending-owner", scope);
    await vi.waitFor(() => expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([["plugin-pending-run"]]));
    const deliverTerminal = () => handleEngineEvents([{
      engine: target.engine, runId: "plugin-pending-run", kind: "done", sessionId: null, seq: 1, data: {},
    }], engineDeps());
    if (early) {
      deliverTerminal();
      expect(useChatStore.getState().streamingByKey[pendingKey]).toBe(true);
    }
    ack.resolve(true);
    await stop;
    if (!early) deliverTerminal();
    expect(useChatStore.getState().streamingByKey[pendingKey]).toBe(true);
    expect(useChatStore.getState().bySession[pendingKey].interrupted).toBeFalsy();
    await useChatStore.getState().interrupt({ ...scope, sessionId: null });
    expect(ipc.interruptSession).toHaveBeenLastCalledWith("user-pending-run");
  });

  it("Bot 解析期间开始刷新历史时拒绝续接，不追加消息", async () => {
    const bot = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    const page = Promise.withResolvers<Awaited<ReturnType<typeof ipc.loadSessionPage>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(bot.promise);
    selectSelectedBot(WS, target.sessionId, { id: "builtin", name: "内置助手", source: "builtIn", avatar: { type: "emoji", value: "🤖" } });
    try {
      const start = startPluginChatRun("loading-owner", def);
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalled());
      const before = useChatStore.getState().bySession[key].messages;
      vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
      const reload = useChatStore.getState().reloadSession(target);
      expect(useChatStore.getState().bySession[key].loading).toBe(true);
      bot.resolve({ id: "builtin", name: "内置助手", icon: null, prompt: "测试", promptHash: "test" });
      try {
        await expect(start).rejects.toThrow("session_busy");
        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(useChatStore.getState().bySession[key].messages).toBe(before);
      } finally {
        page.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
        await reload;
      }
    } finally {
      clearSelectedBot(WS, target.sessionId);
    }
  });

  it("停止 IPC 失败后保留待发轮次并允许重试", async () => {
    const scope = { engine: target.engine, workspacePath: WS };
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "retry-stop", sessionId: null });
    await startPluginChatRun("retry-stop-owner", { ...scope, prompt: "待发" });
    const stop = () => interruptPluginChatRun("retry-stop-owner", scope);
    vi.mocked(ipc.interruptSession).mockRejectedValueOnce(new Error("IPC unavailable"));
    await expect(stop()).rejects.toThrow("IPC unavailable");
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false);
    await expect(stop()).rejects.toThrow();
    expect(useChatStore.getState().streamingByKey[`new:${target.engine}:${WS}`]).toBe(true);
    await stop();
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([["retry-stop"], ["retry-stop"], ["retry-stop"]]);
  });

  it("停止拒绝后延迟到达的 done 正常完成插件轮次", async () => {
    const scope = { engine: target.engine, workspacePath: WS };
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "reject-then-done", sessionId: null });
    await startPluginChatRun("reject-owner", { ...scope, prompt: "运行" });
    vi.mocked(ipc.interruptSession).mockResolvedValue(false);
    await expect(interruptPluginChatRun("reject-owner", scope)).rejects.toThrow("run_stop_failed");
    handleEngineEvents([{ engine: target.engine, runId: "reject-then-done", kind: "done", sessionId: null, seq: 1, data: {} }], engineDeps());
    expect(settledRuns.get("reject-then-done")?.kind).toBe("done");
  });

  it("done 先于停止回执时，只在拒绝后作为正常完成处理且返回 false", async () => {
    const scope = { engine: target.engine, workspacePath: WS };
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "done-before-stop-ack", sessionId: null });
    await startPluginChatRun("done-before-owner", { ...scope, prompt: "运行" });
    const ack = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValue(ack.promise);
    const stop = interruptPluginChatRun("done-before-owner", scope);
    await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalled());
    handleEngineEvents([{ engine: target.engine, runId: "done-before-stop-ack", kind: "done", sessionId: null, seq: 1, data: {} }], engineDeps());
    ack.resolve(false);
    await expect(stop).rejects.toThrow("run_stop_failed");
    expect(settledRuns.get("done-before-stop-ack")?.kind).toBe("done");
  });

  it("停止已知会话期间不停止后发的用户轮次", async () => {
    await startPluginChatRun("known-stop-owner", def);
    const ack = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(ack.promise);
    const stop = interruptPluginChatRun("known-stop-owner", def);
    await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(target.sessionId));
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "replacement-user", sessionId: target.sessionId });
    await useChatStore.getState().send("停止期间发送的新消息", [], undefined, def);
    ack.resolve(true);
    await stop;
    expect(ipc.interruptSession).not.toHaveBeenCalledWith("replacement-user");
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
  });
});

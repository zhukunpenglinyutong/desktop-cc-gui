import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useChatStore } from "@/features/chat/store";
import { handleEngineEvents } from "@/features/chat/store/engine-events";
import { sessionKey } from "@/features/chat/store/persistence";
import { runRouting, settledRuns } from "@/features/chat/store/stream";
import type { EngineEventPayload } from "@/lib/events";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { startPluginChatRun } from "./session-run-bridge";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    getCliConfig: vi.fn(async () => ({ codex: { providers: { A: {}, B: {}, "plugin-provider": {} } } })),
    sendMessage: vi.fn(),
    rememberSessionModel: vi.fn().mockResolvedValue(undefined),
    listEngineModels: vi.fn(),
    getAppSettings: vi.fn(async () => ({})),
    rescanSessions: vi.fn(async () => {}),
  },
}));

let emitEngineEvents: (events: EngineEventPayload[]) => void;
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async (listener: typeof emitEngineEvents) => {
    emitEngineEvents = listener;
    return () => {};
  }),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const store = useChatStore.getState;
const request = {
  engine: "codex",
  workspacePath: "/repo",
  prompt: "检查本次修改",
  model: "plugin-model",
  effort: "high",
  providerId: "plugin-provider",
};
const key = sessionKey(request.engine, null, request.workspacePath);

function deliver(event: EngineEventPayload) {
  handleEngineEvents([event], {
    set: useChatStore.setState,
    get: store,
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  });
  emitEngineEvents?.([event]);
}

describe("插件通过聊天 store 新建 Codex 会话", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useChatStore.setState({
      ...useChatStore.getInitialState(),
      permission: "bypass",
      models: { codex: "user-model" },
      efforts: { codex: "low" },
      providers: { codex: "user-provider" },
    });
    vi.mocked(ipc.sendMessage).mockImplementation(async ({ runId }) => ({
      runId: runId!, sessionId: null,
    }));
  });

  afterEach(() => {
    for (const runId of [...runRouting.keys()]) {
      const done: EngineEventPayload = {
        engine: "codex", runId, sessionId: null, seq: 1, kind: "done", data: {},
      };
      deliver(done);
    }
    settledRuns.clear();
    localStorage.clear();
  });

  it("同一工作区新建插件任务时保留用户的输入和标签页设置", async () => {
    store().startNewChat(request.workspacePath, "codex");
    store().setPermission("plan");
    await store().setEffort("codex", "persistent");
    store().setDraft(key, "用户尚未发送的内容");
    store().setComposerAttachments(key, { images: ["draft.png"], previews: {}, error: null });

    await startPluginChatRun("board", request);

    expect(ipc.listEngineModels).not.toHaveBeenCalled();
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ ...request, permission: "auto" }));
    expect(store().drafts[key]).toBe("用户尚未发送的内容");
    expect(store().composerAttachments[key].images).toEqual(["draft.png"]);
    expect(store().active).toMatchObject({
      sessionId: null, model: "user-model", permission: "plan", effort: "persistent",
    });
    expect(store().bySession[key]?.messages ?? []).toEqual([]);
    expect(store().streamingByKey[key]).toBeFalsy();
  });

  it("其他工作区存在待发草稿时使用插件指定的模型、推理强度和渠道，权限默认为 auto", async () => {
    const otherKey = sessionKey("codex", null, "/other");
    store().startNewChat("/other", "codex");
    store().setPermission("plan");
    await store().setEffort("codex", "persistent");
    store().setDraft(otherKey, "其他工作区的草稿");

    await startPluginChatRun("board", request);

    expect(ipc.listEngineModels).not.toHaveBeenCalled();
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      ...request, sessionId: null, permission: "auto",
    }));
    expect(store().drafts[otherKey]).toBe("其他工作区的草稿");
    expect(store().active).toMatchObject({ workspacePath: "/other", permission: "plan", effort: "persistent" });
    expect(store().permission).toBe("bypass");
  });

  it.each(["ack", "event"])("用户首条图文等待 Persistent 校验时，插件先独立取得原生会话号（%s）", async via => {
    const catalog = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngineModels>>>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(catalog.promise);
    const sessionId = "plugin-session";
    const pluginKey = sessionKey(request.engine, sessionId, request.workspacePath);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({
      runId: runId!, sessionId: via === "ack" ? sessionId : null,
    }));
    useChatStore.setState({ providers: { codex: "A" } });
    store().startNewChat(request.workspacePath, "codex");
    store().setPermission("plan");
    await store().setEffort("codex", "persistent");
    const prompt = "请检查截图中的布局";
    const sending = store().send(prompt, ["user.png"]);
    try {
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith("codex", request.workspacePath, true));
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      const plugin = await startPluginChatRun("board", request);
      expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
        ...request, runId: plugin.runId, sessionId: null, permission: "auto", imagePaths: null,
      }));
      if (via === "event") {
        deliver({ engine: "codex", runId: plugin.runId, sessionId, seq: 1, kind: "session", data: sessionId });
      } else {
        expect(plugin.sessionId).toBe(sessionId);
      }
      expect(runRouting.get(plugin.runId)).toBe(pluginKey);
      expect(store().bySession[pluginKey].messages).toContainEqual(expect.objectContaining({
        role: "user", text: request.prompt,
      }));
      expect(store().active).toMatchObject({
        workspacePath: request.workspacePath, sessionId: null, model: "user-model", permission: "plan", effort: "persistent",
      });
      expect(store().streamingByKey[key]).toBe(true);
      expect(store().bySession[key].messages).toEqual([]);
    } finally {
      catalog.resolve({
        models: [{ id: "user-model", provider: "codex" }],
        authoritative: true,
        supportedReasoningEfforts: { "user-model": ["persistent"] },
      });
      await sending;
    }

    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
      engine: "codex", workspacePath: request.workspacePath, sessionId: null, prompt, imagePaths: ["user.png"],
      model: "user-model", effort: "persistent", providerId: "A", permission: "plan",
    }));
    const [[pluginSend], [userSend]] = vi.mocked(ipc.sendMessage).mock.calls;
    expect(runRouting.get(pluginSend.runId!)).toBe(pluginKey);
    expect(runRouting.get(userSend.runId!)).toBe(key);
  });

  it("用户首轮已发送但尚未取得会话 ID 时，插件新会话使用显式参数和 auto 权限", async () => {
    store().startNewChat(request.workspacePath, "codex");
    store().setPermission("plan");
    await store().setEffort("codex", "medium");
    await store().send("用户的首轮消息", []);
    expect(store().streamingByKey[key]).toBe(true);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      sessionId: null, model: "user-model", effort: "medium", providerId: "user-provider", permission: "plan",
    }));

    await startPluginChatRun("board", request);

    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
      ...request, sessionId: null, permission: "auto",
    }));
    expect(store().active).toMatchObject({ sessionId: null, permission: "plan", effort: "medium" });
  });

  it("插件显式选择 persistent 时按指定模型检查支持情况并以 auto 权限发送", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValueOnce({
      models: [{ id: request.model, provider: "codex" }],
      authoritative: true,
      supportedReasoningEfforts: { [request.model]: ["persistent"] },
    });

    await startPluginChatRun("board", { ...request, effort: "persistent" });

    expect(ipc.listEngineModels).toHaveBeenCalledWith("codex", request.workspacePath, true);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      ...request, sessionId: null, effort: "persistent", permission: "auto",
    }));
  });

  it("只有默认模型支持 persistent 时拒绝插件请求，不把插件提示词写入用户草稿", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValueOnce({
      models: [{ id: request.model, provider: "codex" }, { id: "user-model", provider: "codex" }],
      authoritative: true,
      supportedReasoningEfforts: { "user-model": ["persistent"], [request.model]: ["high"] },
    });

    await expect(startPluginChatRun("board", { ...request, effort: "persistent" }))
      .rejects.toThrow(i18n.t("chat.effortPersistentUnavailable"));

    expect(ipc.listEngineModels).toHaveBeenCalledWith("codex", request.workspacePath, true);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(store().drafts[key]).toBeUndefined();
    expect(store().bySession[key]?.messages ?? []).toEqual([]);
    expect(store().streamingByKey[key]).toBeFalsy();
  });
});

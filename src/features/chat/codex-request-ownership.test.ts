import { conversationIpc } from "./chat-ipc-test-fixture";
import { deps, resetTurn } from "./chat-turn-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { useChatStore } from "./store";
import { handleEngineEvents, unregisterRunLifecycle, type EngineEventDeps } from "./store/engine-events";
import { rememberCodexPermission } from "./store/permissions";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION, hasUnackedSend, runRouting, settledRuns, untrackRun } from "./store/stream";

vi.mock("@/lib/platform", async original => ({
  ...await original<typeof import("@/lib/platform")>(),
  isWeb: false,
}));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    ...conversationIpc(),
    getCliConfig: vi.fn(async () => ({ codex: { providers: { A: {}, B: {} } } })),
    listEngineModels: vi.fn(),
    listWorkspaces: vi.fn(async () => []),
    removeWorkspace: vi.fn(async () => {}),
    setCurrentProvider: vi.fn(async () => {}),
    rememberSessionProvider: vi.fn(async () => {}),
    isSessionEffortPending: vi.fn(() => false),
    computerUseSetActive: vi.fn(async () => {}),
    liveRuns: vi.fn(async () => []),
  },
}));

const queue = vi.hoisted(() => ({} as Pick<EngineEventDeps, "drainQueue">));
vi.mock("./store/messaging", async original => {
  const actual = await original<typeof import("./store/messaging")>();
  return {
    ...actual,
    createMessagingActions(input: Parameters<typeof actual.createMessagingActions>[0]) {
      const actions = actual.createMessagingActions(input);
      queue.drainQueue = actions.drainQueue;
      return actions;
    },
  };
});

const get = useChatStore.getState;
const engine = "codex";
const model = "gpt-6.3-astra";
const workspacePath = "/tmp/codex-origin";
const sessionId = "session-owner";
const key = sessionKey(engine, sessionId, workspacePath);
const draftKey = sessionKey(engine, null, workspacePath);
const permissionKey = "ccgui-next.codexPermission:v1:" + JSON.stringify([workspacePath, sessionId]);
const tab = { engine, workspacePath, sessionId, model };
const draft = { ...tab, sessionId: null };
const meta: SessionMeta = {
  ...tab, title: "检查", filePath: "session.jsonl", fileSize: 1, fileMtimeMs: 1,
  preview: "", createdAt: 1, updatedAt: 2, messageCount: 2, pinned: false, customTitle: null,
};
const catalog = {
  authoritative: true,
  models: [{ id: model, provider: engine }],
  supportedReasoningEfforts: { [model]: ["persistent"] },
};

beforeEach(() => {
  resetTurn({
    activeEngine: engine, permission: "auto", drafts: {}, composerAttachments: {},
    efforts: { codex: "high" }, models: { codex: model }, providers: {}, sessions: [],
    engines: [{
      id: engine, available: true, enabled: true, supportsImages: true, supportsComputerUse: true,
      permissions: ["manual", "auto", "plan", "bypass"],
    }],
    workspaces: [{ id: "root", name: "demo", path: workspacePath, lastOpenedAt: null, sortOrder: null, groupId: null }],
    archivedSessionKeys: {}, createdSessionKeys: {}, restoredSessionKeys: {}, nextChatModel: undefined,
    sessionContributions: {}, retryingByKey: {}, pendingPlanReviewsByKey: {},
  });
  settledRuns.clear();
  vi.mocked(ipc.getCliConfig).mockReset();
  vi.mocked(ipc.sendMessage).mockReset().mockImplementation(async args => ({ runId: args.runId!, sessionId }));
  vi.mocked(ipc.listEngineModels).mockReset().mockResolvedValue(catalog);
});

afterEach(() => {
  for (const runId of runRouting.keys()) {
    unregisterRunLifecycle(runId);
    untrackRun(runId);
  }
  runRouting.clear();
});

function finish(runId: string) {
  handleEngineEvents([{ engine, sessionId, runId, seq: 2, kind: "done", data: { usage: null } }], { ...deps(), ...queue });
}

function announce(runId: string) {
  handleEngineEvents([{ engine, sessionId, runId, seq: 1, kind: "session", data: sessionId }], deps());
}

async function openPersistent() {
  useChatStore.setState({ openTabs: [tab], active: tab, sessions: [meta], bySession: { [key]: { ...EMPTY_SESSION } } });
  get().setPermission("bypass");
  await get().setEffort(engine, "persistent");
}

function changeInAnotherWindow(mode: "bypass" | "manual") {
  const oldValue = localStorage.getItem(permissionKey);
  localStorage.setItem(permissionKey, mode);
  window.dispatchEvent(new StorageEvent("storage", { key: permissionKey, newValue: mode, oldValue }));
}

async function holdCatalog(send: () => Promise<boolean>) {
  const gate = Promise.withResolvers<typeof catalog>();
  vi.mocked(ipc.listEngineModels).mockReturnValueOnce(gate.promise);
  const sending = send();
  await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith(engine, workspacePath, true));
  return () => {
    gate.resolve(catalog);
    return sending;
  };
}

it.each(["local", "closed", "closed and restored"])("rejects a full-access request revoked while loading models (%s)", async mode => {
  await openPersistent();
  const release = await holdCatalog(() => get().send("检查", ["draft.png"]));
  if (mode === "local") {
    get().setPermission("manual");
  } else {
    get().closeTab(engine, sessionId, workspacePath);
    changeInAnotherWindow("manual");
    if (mode === "closed and restored") changeInAnotherWindow("bypass");
    await get().selectSession(engine, sessionId, workspacePath);
    expect(get().active?.permission).toBe(mode === "closed" ? "manual" : "bypass");
  }
  await release();
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  expect(get().drafts[key]).toBe("检查");
  expect(get().composerAttachments[key]?.images).toEqual(["draft.png"]);
  expect(hasUnackedSend(key)).toBe(false);
});

it("keeps revoked computer use manual when a later ordinary turn starts and finishes", async () => {
  await openPersistent();
  const release = await holdCatalog(() => get().send("A", ["a.png"], { computerUse: true }));
  get().setDraft(key, "C");
  changeInAnotherWindow("manual");
  changeInAnotherWindow("bypass");
  await release();
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  const saved = { text: "A", images: ["a.png"], computerUse: true, manualOnly: true };
  expect(get().bySession[key].queue).toMatchObject([saved]);
  expect(get().drafts[key]).toBe("C");
  get().setDraft(key, "");
  await get().send("C", []);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ prompt: "C", computerUse: false }));
  finish(vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!);
  await Promise.resolve();
  expect(get().bySession[key].queue).toMatchObject([saved]);
  expect(get().bySession[key].streaming).toBe(false);
  expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
});

it("does not assign an observer's session or permissions to a local draft", async () => {
  get().startNewChat(workspacePath, engine);
  get().setPermission("bypass");
  get().setDraft(draftKey, "本地草稿");
  announce("other-client");
  finish("other-client");
  expect(get().active).toMatchObject({ engine, workspacePath, sessionId: null, permission: "bypass" });
  expect(get().drafts[draftKey]).toBe("本地草稿");
  expect(localStorage.getItem(permissionKey)).toBeNull();
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "local", sessionId: "different" });
  await get().send("本地草稿", []);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ sessionId: null, permission: "bypass" }));
});

it.each(["ack", "event"])("keeps the next provider selected while awaiting the first session ID via %s", async path => {
  get().startNewChat(workspacePath, engine);
  await get().setProvider(engine, "A");
  await get().setEffort(engine, "persistent");
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "first", sessionId: path === "ack" ? sessionId : null });
  const release = await holdCatalog(() => get().send("第一轮", []));
  await get().setProvider(engine, "B");
  await release();
  if (path === "event") announce("first");
  finish("first");
  await get().send("第二轮", []);
  expect(vi.mocked(ipc.sendMessage).mock.calls.map(([r]) => r.providerId)).toEqual(["A", "B"]);
  expect(ipc.rememberSessionProvider).toHaveBeenLastCalledWith(engine, sessionId, "B");
});

it("discards the pending request and its state on external archival", async () => {
  await openPersistent();
  const release = await holdCatalog(() => get().send("检查", ["a.png"]));
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([meta]);
  await get().refreshSessions();
  expect(get().bySession[key]).toBeUndefined();
  await release();
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  expect(get().bySession[key]).toBeUndefined();
  expect(get().streamingByKey[key]).toBeFalsy();
  expect(hasUnackedSend(key)).toBe(false);
});

it("restores read-only and Persistent with an unsent text draft after closing the tab", async () => {
  get().startNewChat(workspacePath, engine);
  get().setPermission("manual");
  await get().setEffort(engine, "persistent");
  get().setDraft(draftKey, "继续检查");
  get().closeTab(engine, null, workspacePath);
  get().startNewChat(workspacePath, engine);
  expect(get().drafts[draftKey]).toBe("继续检查");
  await get().send("继续检查", []);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    model, permission: "manual", effort: "persistent",
  }));
});

it("keeps the model of a closed draft with unsent images on a cross-engine /new", async () => {
  get().startNewChat(workspacePath, engine);
  get().setPermission("manual");
  await get().setEffort(engine, "persistent");
  vi.mocked(ipc.listEngineModels).mockRejectedValueOnce(new Error("offline"));
  await get().send("检查图片", ["a.png"]);
  get().closeTab(engine, null, workspacePath);
  get().startNewChat(workspacePath, "claude");
  await get().setModel(engine, "standard");
  get().setActiveEngine(engine);
  get().startNewChat(workspacePath);
  expect(get().drafts[draftKey]).toBe("检查图片");
  expect(get().composerAttachments[draftKey]?.images).toEqual(["a.png"]);
  await get().send("检查图片", ["a.png"]);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    model, permission: "manual", effort: "persistent", imagePaths: ["a.png"],
  }));
});

function expectNoPluginDraft() {
  expect(Object.keys(get().bySession).filter(id => id.startsWith("plugin:"))).toEqual([]);
  expect(Object.keys(get().streamingByKey).filter(id => id.startsWith("plugin:"))).toEqual([]);
  expect(Object.keys(get().sessionContributions).filter(id => id.startsWith("codex/plugin:"))).toEqual([]);
}

it.each(["ack", "event"])("keeps session instructions on plugin ID adoption via %s without sharing the user's draft", async path => {
  get().startNewChat(workspacePath, engine);
  get().setPermission("bypass");
  get().setDraft(draftKey, "本地草稿");
  const instruction = {
    id: "board", content: "保留项目列表", placement: "system-tail", visibility: "internal", persistence: "session",
  } as const;
  let first = true;
  const dispose = registerTurnHooks("test.plugin-ownership", { beforeTurn: () => {
    if (!first) return;
    first = false;
    return { promptContributions: [instruction] };
  } });
  try {
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "plugin-first", sessionId: path === "ack" ? sessionId : null });
    await get().send("创建", [], { onStarted: vi.fn() }, draft);
    if (path === "event") announce("plugin-first");
    finish("plugin-first");
    expectNoPluginDraft();
    expect(get().drafts[draftKey]).toBe("本地草稿");
    expect(get().active).toMatchObject({ sessionId: null, permission: "bypass" });
    await get().send("继续", [], { onStarted: vi.fn() }, tab);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    for (const [request] of vi.mocked(ipc.sendMessage).mock.calls) {
      expect(request.promptContributions).toContainEqual(expect.objectContaining({ content: instruction.content }));
    }
    finish(vi.mocked(ipc.sendMessage).mock.calls[1][0].runId!);
    await get().send("本地草稿", []);
    expect(vi.mocked(ipc.sendMessage).mock.calls[2][0].promptContributions)
      .not.toContainEqual(expect.objectContaining({ content: instruction.content }));
  } finally {
    dispose();
  }
});

it("releases each temporary plugin session after catalog failure", async () => {
  const onStarted = vi.fn();
  vi.mocked(ipc.listEngineModels).mockRejectedValue(new Error("offline"));
  for (let index = 0; index < 10; index++) {
    await expect(get().send("创建", [], { onStarted }, { ...draft, effort: "persistent" })).rejects.toThrow();
  }
  expect(ipc.listEngineModels).toHaveBeenCalledTimes(10);
  expect(onStarted).not.toHaveBeenCalled();
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  expectNoPluginDraft();
});

it("releases the temporary plugin session if its workspace disappears during validation", async () => {
  const onStarted = vi.fn();
  const release = await holdCatalog(() => get().send("创建", [], { onStarted }, { ...draft, effort: "persistent" }));
  await get().removeWorkspace("root");
  await expect(release()).rejects.toThrow();
  expect(onStarted).not.toHaveBeenCalled();
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  expectNoPluginDraft();
});

it.each([false, true])("resolves a saved provider alias only when the suffix is unique (ambiguous=%s)", async ambiguous => {
  const config = await ipc.getCliConfig();
  const providers = config.codex.providers;
  providers.plugin_model_switcher_custom_123 = providers.A;
  if (ambiguous) providers.other_custom_123 = providers.B;
  delete providers.A;
  delete providers.B;
  vi.mocked(ipc.getCliConfig).mockResolvedValue(config);
  await openPersistent();
  await get().setProvider(engine, "custom_123");
  await get().send("检查", []);
  if (ambiguous) {
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(get().drafts[key]).toBe("检查");
  } else {
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      prompt: "检查", effort: "persistent",
    }));
  }
});

it.each(["A", null])("keeps failed computer use on its original channel %s after a switch", async provider => {
  get().startNewChat(workspacePath, engine);
  if (provider) await get().setProvider(engine, provider);
  get().setPermission("bypass");
  await get().setEffort(engine, "persistent");
  const gate = Promise.withResolvers<typeof catalog>();
  vi.mocked(ipc.listEngineModels).mockReturnValueOnce(gate.promise);
  const sending = get().send("private A", ["private.png"], { computerUse: true });
  await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalled());
  await get().setProvider(engine, "B");
  get().setDraft(draftKey, "C");
  gate.reject(new Error("catalog offline"));
  await sending;
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  get().setDraft(draftKey, "");
  await get().send("C", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const sent = vi.mocked(ipc.sendMessage).mock.calls[0][0];
  expect.soft(sent).toMatchObject({ prompt: "C", providerId: "B", computerUse: false, permission: "bypass",
    workspacePath, imagePaths: null });
  finish(sent.runId!);
  await vi.waitFor(() => expect(get().bySession[key].streaming).toBe(false));
  expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  expect(get().bySession[key].queue).toMatchObject([{
    text: "private A", images: ["private.png"], computerUse: true, source: { provider }, manualOnly: true,
  }]);
});

it("observes a revoke and restore before the storage events are delivered", async () => {
  await openPersistent();
  const release = await holdCatalog(() => get().send("private A", [], { computerUse: true }));
  rememberCodexPermission({ ...tab, permission: "manual" });
  rememberCodexPermission({ ...tab, permission: "bypass" });
  await release();
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  expect(get().bySession[key].streaming).toBe(false);
});

it("keeps a later draft separate from revoked computer use during plugin preparation", async () => {
  await openPersistent();
  const started = Promise.withResolvers<void>();
  const wait = Promise.withResolvers<void>();
  const clear = registerTurnHooks("review", { beforeTurn: async () => { started.resolve(); await wait.promise; } });
  try {
    const pending = get().send("private A", ["private.png"], { computerUse: true });
    await started.promise;
    get().setDraft(key, "C");
    get().setPermission("manual");
    wait.resolve();
    await pending;
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect.soft(get().drafts[key]).toBe("C");
    expect(get().bySession[key].queue).toMatchObject([{
      text: "private A", images: ["private.png"], computerUse: true, manualOnly: true,
    }]);
    expect(get().bySession[key].messages).toEqual([]);
  } finally { wait.resolve(); clear(); }
});

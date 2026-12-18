import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "./store";
import { handleEngineEvents, type EngineEventDeps } from "./store/engine-events";
import { OPEN_TABS_KEY, PERMISSION_PREF_KEY, persistTabs, readPersistedTabs, sessionKey } from "./store/persistence";
import { tabPermission } from "./store/permissions";
import { EMPTY_SESSION, resolveSessionModel, resolveSessionEffort, runRouting } from "./store/stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    listPlanReviews: vi.fn(async () => []),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    listEngineModels: vi.fn(),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    interruptSession: vi.fn(async () => true),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    rescanSessions: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const WS = "S:\\AIWorker\\demo";
const SID = "01a08ac1-a5b3-4a3f-9a4a-1ac1a08ac1a5";
const KEY = sessionKey("omp", SID, WS);
/** What the picker itself sent: the provider is part of the id. */
const SENT = "agentrouter qunyou/deepseek-v4-flash";

function meta(model?: string, effort?: string): SessionMeta {
  return {
    engine: "omp",
    sessionId: SID,
    workspacePath: WS,
    filePath: "s.jsonl",
    fileSize: 1,
    fileMtimeMs: 1,
    title: "继续任务",
    preview: "",
    createdAt: 1,
    updatedAt: 2,
    messageCount: 2,
    pinned: false,
    customTitle: null,
    model: model ?? null,
    effort: effort ?? null,
  };
}

function deps(): EngineEventDeps {
  return {
    set: useChatStore.setState,
    get: useChatStore.getState,
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}

describe("a session's provider and model memory", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    runRouting.clear();
    useChatStore.setState({
      openTabs: [],
      active: null,
      unseen: {},
      sessions: [],
      models: { omp: "千刀哥-cc/claude-opus-5" },
      bySession: {},
      streamingByKey: {},
    });
  });

  it("adopts the model we remembered when the session is opened", async () => {
    useChatStore.setState({ sessions: [meta(SENT)] });

    await useChatStore.getState().selectSession("omp", SID, WS);

    const session = useChatStore.getState().bySession[KEY]!;
    // The engine's transcript only carries the bare name; without this the
    // chip showed the engine default and the next send ran that instead.
    expect(session.activeModel).toBe(SENT);
  });

  it("falls back to the engine default for a session we never sent to", async () => {
    useChatStore.setState({ sessions: [meta()] });

    await useChatStore.getState().selectSession("omp", SID, WS);

    expect(useChatStore.getState().bySession[KEY]!.activeModel ?? null).toBeNull();
  });

  it("remembers the resolved model on a send into an existing session", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      sessions: [meta(SENT)],
      active: tab,
      openTabs: [tab],
      bySession: { [KEY]: { ...EMPTY_SESSION, activeModel: SENT, requestedModel: SENT } },
    });

    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.rememberSessionModel)).toHaveBeenCalledWith("omp", SID, SENT);
    expect(resolveSessionModel(tab, useChatStore.getState().bySession[KEY], "default/x")).toBe(SENT);
  });

  it("remembers a brand-new session's model once the engine names it", async () => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS };
    useChatStore.setState({ active: tab, openTabs: [tab] });

    await useChatStore.getState().send("继续", []);
    // No id yet: nothing to file the model under.
    expect(vi.mocked(ipc.rememberSessionModel)).not.toHaveBeenCalled();

    handleEngineEvents(
      [{ runId: "run-1", sessionId: null, engine: "omp", seq: 1, kind: "session", data: SID }],
      deps(),
    );

    expect(vi.mocked(ipc.rememberSessionModel)).toHaveBeenCalledWith(
      "omp",
      SID,
      useChatStore.getState().models.omp,
    );
  });

  it("keeps the qualified model when the engine reports the bare name", () => {
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION, activeModel: SENT } },
    });

    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 1, kind: "model", data: "deepseek-v4-flash" }],
      deps(),
    );
    expect(useChatStore.getState().bySession[KEY]!.activeModel).toBe(SENT);

    // A genuinely different model still lands.
    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 2, kind: "model", data: "glm-5.3" }],
      deps(),
    );
    expect(useChatStore.getState().bySession[KEY]!.activeModel).toBe("glm-5.3");
  });

  it("tracks the effort the run actually reports, ignoring blanks and repeats", () => {
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION, activeEffort: "medium" } },
    });

    // The engine's own report wins over the launch-time value.
    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 1, kind: "effort", data: "high" }],
      deps(),
    );
    expect(useChatStore.getState().bySession[KEY]!.activeEffort).toBe("high");

    // A repeat of the same level is a no-op: the store object is untouched.
    const before = useChatStore.getState().bySession;
    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 2, kind: "effort", data: "high" }],
      deps(),
    );
    expect(useChatStore.getState().bySession).toBe(before);

    // Blank payloads never clear the known level.
    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 3, kind: "effort", data: "  " }],
      deps(),
    );
    expect(useChatStore.getState().bySession[KEY]!.activeEffort).toBe("high");
  });

  it("adopts the reasoning level this session ran when it is opened", async () => {
    useChatStore.setState({ sessions: [meta(SENT, "xhigh")] });

    await useChatStore.getState().selectSession("omp", SID, WS);

    // The reported gap: reopening showed (and sent) the engine default.
    expect(useChatStore.getState().bySession[KEY]!.activeEffort).toBe("xhigh");
  });

  it("sends the session's level, not the engine default, and remembers it", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [KEY]: { ...EMPTY_SESSION, activeEffort: "xhigh" } },
      efforts: { omp: "medium" },
    });

    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ effort: "xhigh" }),
    );
    expect(vi.mocked(ipc.rememberSessionEffort)).toHaveBeenCalledWith("omp", SID, "xhigh");
    expect(
      resolveSessionEffort(tab, useChatStore.getState().bySession[KEY], "medium"),
    ).toBe("xhigh");
  });

  it("uses a refreshed session effort after another client changes it", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      sessions: [meta(SENT, "xhigh")],
      engines: [],
      bySession: { [KEY]: { ...EMPTY_SESSION, activeEffort: "xhigh" } },
      efforts: { omp: "medium" },
    });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([meta(SENT, "low")]);

    await useChatStore.getState().refreshSessions();
    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ effort: "low" }),
    );
  });

  it("preserves legacy read-only tabs without carrying global plan or bypass into Codex", () => {
    const tab = { engine: "codex", sessionId: SID, workspacePath: WS };
    localStorage.setItem(OPEN_TABS_KEY, JSON.stringify([tab]));
    localStorage.setItem(PERMISSION_PREF_KEY, "manual");
    expect(readPersistedTabs()[0].permission).toBe("manual");
    localStorage.setItem(PERMISSION_PREF_KEY, "plan");
    expect(readPersistedTabs()[0].permission).toBe("manual");
    for (const mode of ["plan", "bypass"] as const) {
      localStorage.setItem(PERMISSION_PREF_KEY, mode);
      localStorage.setItem(OPEN_TABS_KEY, JSON.stringify([tab]));
      expect(tabPermission("codex", readPersistedTabs()[0], mode)).toBe("auto");
      expect(tabPermission("claude", null, mode)).toBe(mode);
    }
    persistTabs([tab], tab);
    localStorage.setItem(PERMISSION_PREF_KEY, "manual");
    expect(readPersistedTabs()[0].permission).toBe("auto");
  });

  it("keeps other engines' permissions unchanged without a Codex tab", () => {
    useChatStore.setState({ activeEngine: "codex", permission: "auto" });
    useChatStore.getState().setPermission("bypass");
    expect(useChatStore.getState().permission).toBe("auto");
    expect(localStorage.getItem(PERMISSION_PREF_KEY)).toBeNull();
  });

  describe("Codex Persistent sends", () => {
    const store = useChatStore.getState;
    const model = "gpt-6.3-astra";
    const key = sessionKey("codex", null, WS);
    const nativeKey = sessionKey("codex", SID, WS);
    beforeEach(async () => {
      useChatStore.setState({
        models: { codex: model, claude: "sonnet" }, efforts: { codex: "high", claude: "low" },
        drafts: {}, composerAttachments: {}, permission: "auto",
      });
      vi.mocked(ipc.listEngineModels).mockResolvedValue({
        models: [{ id: model, provider: "codex" }], authoritative: true,
        supportedReasoningEfforts: { [model]: ["persistent"] },
      });
      store().startNewChat(WS, "codex");
      await store().setEffort("codex", "persistent");
    });

    it("keeps the chosen model when another draft changes the default", async () => {
      store().startNewChat("D:/other", "codex");
      await store().setModel("codex", "other-model");
      store().focusTab("codex", null, WS);
      await store().send("first", []);
      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ model, effort: "persistent" }));
    });

    it.each(["event", "ack"])("keeps next-turn effort across session adoption by %s", async path => {
      const launch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
      const sending = store().send("first", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalled());
      await store().setEffort("codex", "medium");
      const runId = "first-" + path;
      launch.resolve({ runId, sessionId: path === "ack" ? SID : null });
      await sending;
      if (path === "event") {
        handleEngineEvents([{ runId, sessionId: null, engine: "codex", seq: 1, kind: "session", data: SID }], deps());
      }
      handleEngineEvents([{ runId, sessionId: SID, engine: "codex", seq: 2, kind: "effort", data: "persistent" }], deps());
      expect(store().active?.sessionId).toBe(SID);
      expect(resolveSessionEffort(store().active, store().bySession[nativeKey], "high")).toBe("medium");
      expect(ipc.rememberSessionEffort).toHaveBeenLastCalledWith("codex", SID, "medium");
      handleEngineEvents([{ runId, sessionId: SID, engine: "codex", seq: 3, kind: "done", data: { usage: null } }], deps());
      expect(store().bySession[nativeKey].streaming).toBe(false);
      await store().send("second", []);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
        sessionId: SID, model, effort: "medium", prompt: "second",
      }));
      expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
      expect(store().bySession[nativeKey].nextEffort).toBeUndefined();
    });

    it("recovers a cancelled request before the catalog returns", async () => {
      const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngineModels>>>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("keep", ["a.png"]);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalled());
      await store().interrupt();
      expect(store().drafts[key]).toBe("keep");
      expect(store().composerAttachments[key]?.images).toEqual(["a.png"]);
      pending.resolve({ models: [], authoritative: true });
      await sending;
      expect(ipc.sendMessage).not.toHaveBeenCalled();
    });

    it("keeps a failed request ahead of later messages and isolates the queue on engine switch", async () => {
      const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngineModels>>>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      store().setPermission("manual");
      const sending = store().send("A", ["a.png"]);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalled());
      store().queueMessage("B", ["b.png"]);
      store().setDraft(key, "C");
      pending.reject(new Error("timeout"));
      await sending;
      expect(store().bySession[key].queue.map(item => item.text)).toEqual(["A", "B"]);
      store().setActiveEngine("claude");
      expect(store().drafts[key]).toBe("C");
      expect(store().bySession[sessionKey("claude", null, WS)]?.queue ?? []).toEqual([]);
      expect(store().openTabs).toHaveLength(2);
      expect(store().bySession[key].queue[1].images).toEqual(["b.png"]);
      store().focusTab("codex", null, WS);
      expect(store().active?.permission).toBe("manual");
      store().setDraft(key, "");
      await store().send("C", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
        prompt: "A", permission: "manual", engine: "codex",
      })));
      expect(store().bySession[key].queue.map(item => item.text)).toEqual(["B", "C"]);
    });

    it("separates the running effort from later client changes", async () => {
      const active = { engine: "codex", sessionId: SID, workspacePath: WS, model };
      useChatStore.setState({ active, openTabs: [active], bySession: { [nativeKey]: EMPTY_SESSION } });
      const runId = "refresh-turn";
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: SID });
      await store().send("first", []);
      await store().setEffort("codex", "persistent");
      vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta(model, "persistent"), engine: "codex" }]);
      await store().refreshSessions();
      const delayed = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listSessions>>>();
      vi.mocked(ipc.listSessions).mockReturnValueOnce(delayed.promise);
      const refresh = store().refreshSessions();
      const event = { runId, sessionId: SID, engine: "codex" };
      handleEngineEvents([
        { ...event, seq: 1, kind: "delta", data: "reply" },
        { ...event, seq: 2, kind: "done", data: { usage: null } },
      ], deps());
      delayed.resolve([{ ...meta(model, "high"), engine: "codex" }]);
      await refresh;
      expect(store().bySession[nativeKey].nextEffort).toBe("persistent");
      expect(store().bySession[nativeKey].messages.at(-1)?.effort).toBe("high");
      vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta(model, "medium"), engine: "codex" }]);
      await store().refreshSessions();
      await store().send("second", []);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ effort: "medium" }));
    });

    it("keeps the explicitly chosen model for /new without changing the default", async () => {
      const source = { engine: "claude", sessionId: SID, workspacePath: WS };
      useChatStore.setState({ active: source, openTabs: [source], activeEngine: "claude", models: { codex: "default" } });
      await store().setModel("codex", model);
      store().setActiveEngine("codex");
      store().startNewChat(WS);
      expect(store().active?.model).toBe(model);
      expect(store().models.codex).toBe("default");
    });

    it("keeps text and pictures separate when both drafts are occupied", () => {
      const otherKey = sessionKey("claude", null, WS);
      store().setDraft(key, "codex");
      store().setComposerAttachments(key, { images: ["one.png"], previews: {}, error: null });
      store().startNewChat(WS, "claude");
      store().setDraft(otherKey, "claude");
      store().setComposerAttachments(otherKey, { images: ["two.png"], previews: {}, error: null });
      store().setActiveEngine("codex");
      expect(store().drafts).toMatchObject({ [key]: "codex", [otherKey]: "claude" });
      expect(store().composerAttachments[key].images).toEqual(["one.png"]);
      expect(store().composerAttachments[otherKey].images).toEqual(["two.png"]);
    });

    it("retains failed and waiting messages in order and retries once", async () => {
      vi.mocked(ipc.listEngineModels).mockRejectedValueOnce(new Error("catalog timeout"));
      for (const text of ["one", "two", "three"]) store().queueMessage(text, ["image.png"]);
      const queue = store().bySession[key].queue;
      await store().sendQueuedNow(queue[0].id, key);
      await vi.waitFor(() => expect(store().bySession[key].error).toContain("catalog timeout"));
      expect(store().bySession[key].queue).toEqual(queue);
      expect(store().bySession[key].messages).toEqual([]);
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
      await store().sendQueuedNow(queue[0].id, key);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      expect(store().bySession[key].queue).toEqual(queue.slice(1));
    });

    it("clears Codex launch parameters when retargeting a stopped first turn", async () => {
      useChatStore.setState({ bySession: { [key]: {
        ...EMPTY_SESSION, requestedModel: model, activeModel: model, activeEffort: "persistent",
        activeProvider: "codex-channel", interrupted: true,
      } } });
      store().setActiveEngine("claude");
      await store().send("retry", []);
      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
        engine: "claude", model: "sonnet", effort: "low", providerId: null,
      }));
    });

    it("restores the draft on rejection and uses the next engine's own defaults", async () => {
      vi.mocked(ipc.listEngineModels).mockResolvedValueOnce({ models: [], authoritative: true });
      await store().send("first", ["image.png"]);
      expect(store().drafts[key]).toBe("first");
      expect(store().composerAttachments[key].images).toEqual(["image.png"]);
      expect(store().bySession[key].messages).toEqual([]);
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      store().setActiveEngine("claude");
      await store().send("second", []);
      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
        engine: "claude", model: "sonnet", effort: "low",
      }));
    });
  });

  it("isolates Codex permissions and Persistent in split panes, including background sends", async () => {
    const model = "gpt-6.3-astra";
    const left = { engine: "codex", sessionId: "left", workspacePath: WS, model };
    const right = { ...left, sessionId: "right" };
    const leftKey = sessionKey("codex", "left", WS);
    const rightKey = sessionKey("codex", "right", WS);
    const store = useChatStore.getState;
    useChatStore.setState({
      active: right, openTabs: [left, right], activeEngine: "codex", permission: "auto",
      efforts: { codex: "high" },
      bySession: { [leftKey]: EMPTY_SESSION, [rightKey]: EMPTY_SESSION },
    });
    store().setPermission("plan", left);
    await store().setEffort("codex", "persistent", left);
    expect(store().active).toEqual(right);
    expect(tabPermission("codex", right, store().permission)).toBe("auto");
    expect(store().efforts.codex).toBe("high");
    expect(store().bySession[rightKey].activeEffort).toBeFalsy();
    expect(localStorage.getItem(PERMISSION_PREF_KEY)).toBeNull();

    const catalog = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngineModels>>>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(catalog.promise);
    store().queueMessage("queued", [], undefined, left);
    const queued = store().bySession[leftKey].queue[0];
    const sending = store().sendQueuedNow(queued.id, leftKey);
    await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalled());
    store().setPermission("manual", right);
    expect(readPersistedTabs().map(tab => tab.permission)).toEqual(["plan", "manual"]);
    catalog.resolve({
      models: [{ id: model, provider: "codex" }], authoritative: true,
      supportedReasoningEfforts: { [model]: ["persistent"] },
    });
    await sending;
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      sessionId: "left", permission: "plan", effort: "persistent",
    })));
    await store().send("other", [], undefined, right);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
      sessionId: "right", permission: "manual", effort: "high",
    }));
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
  });

  it("keeps a draft's plan and Persistent selection through native session adoption", async () => {
    const store = useChatStore.getState;
    const model = "gpt-6.3-astra";
    useChatStore.setState({ models: { codex: model }, efforts: { codex: "high" }, permission: "auto" });
    store().startNewChat(WS, "codex");
    store().setPermission("plan");
    await store().setEffort("codex", "persistent");
    store().startNewChat("D:/other", "codex");
    expect(store().active?.effort).toBeUndefined();
    expect(store().active?.permission).toBeUndefined();
    store().focusTab("codex", null, WS);
    expect(store().active).toMatchObject({ effort: "persistent", permission: "plan" });
    vi.mocked(ipc.listEngineModels).mockResolvedValueOnce({
      models: [{ id: model, provider: "codex" }], authoritative: true,
      supportedReasoningEfforts: { [model]: ["persistent"] },
    });
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "draft-run", sessionId: SID });
    await store().send("draft", []);
    expect(store().active).toMatchObject({ sessionId: SID, permission: "plan" });
    expect(store().bySession[sessionKey("codex", SID, WS)].activeEffort).toBe("persistent");
    expect(store().efforts.codex).toBe("high");
    store().focusTab("codex", null, "D:/other");
    store().setPermission("bypass");
    await store().setEffort("codex", "persistent");
    await store().setEffort("codex", "medium");
    expect(store().efforts.codex).toBe("high");
    store().setActiveEngine("claude");
    expect(store().active?.permission).toBeUndefined();
    expect(store().active?.effort).toBeUndefined();
    expect(store().openTabs[0].permission).toBe("plan");
  });

  it("cancels a Persistent send while the model catalog is loading", async () => {
    const model = "gpt-6.3-astra";
    const tab = { engine: "codex", sessionId: SID, workspacePath: WS, model };
    const key = sessionKey("codex", SID, WS);
    useChatStore.setState({
      active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, activeEffort: "persistent" } },
    });
    const catalog = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngineModels>>>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(catalog.promise);
    const sending = useChatStore.getState().send("long task", []);
    await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalled());
    await useChatStore.getState().interrupt(tab);
    catalog.resolve({
      models: [{ id: model, provider: "codex" }], authoritative: true,
      supportedReasoningEfforts: { [model]: ["persistent"] },
    });
    await sending;
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[key].streaming).toBe(false);
    expect([...runRouting.values()]).not.toContain(key);
  });

  it.each([true, false])("sends a saved Codex Persistent effort only with catalog support (%s)", async (supported) => {
    const model = "gpt-6.3-astra";
    const tab = { engine: "codex", sessionId: SID, workspacePath: WS, model };
    const key = sessionKey(tab.engine, SID, WS);
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, activeEffort: "persistent" } },
    });
    vi.mocked(ipc.listEngineModels).mockResolvedValueOnce({
      models: [{ id: model, name: model, provider: "codex" }],
      authoritative: true,
      supportedReasoningEfforts: { [model]: supported ? ["high", "persistent"] : ["high"] },
    });

    await useChatStore.getState().send("继续", []);
    if (supported) {
      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ model, effort: "persistent" }));
      expect(ipc.rememberSessionEffort).toHaveBeenCalledWith("codex", SID, "persistent");
    } else {
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(useChatStore.getState().bySession[key]?.error).toBeTruthy();
    }
  });

  it("keeps a running Claude model when session refresh returns its saved alias", async () => {
    const tab = { engine: "claude", sessionId: SID, workspacePath: WS, model: "haiku" };
    const key = sessionKey(tab.engine, SID, WS);
    const model = "gpt-6-astra-cc-format[1m]";
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      engines: [],
      bySession: { [key]: { ...EMPTY_SESSION, activeModel: model, streaming: true } },
    });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta("haiku"), engine: "claude" }]);

    await useChatStore.getState().refreshSessions();

    expect(useChatStore.getState().bySession[key]!.activeModel).toBe(model);
    expect(useChatStore.getState().openTabs[0].model).toBe("haiku");
  });

  it("falls back to the engine default when the session never recorded a level", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [KEY]: { ...EMPTY_SESSION } },
      efforts: { omp: "medium" },
    });

    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ effort: "medium" }),
    );
  });

  it("files a brand-new session's level once the engine names it", async () => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS, effort: "high" as const };
    useChatStore.setState({ active: tab, openTabs: [tab], efforts: {} });

    await useChatStore.getState().send("继续", []);
    // No id yet: nothing to file the level under.
    expect(vi.mocked(ipc.rememberSessionEffort)).not.toHaveBeenCalled();

    handleEngineEvents(
      [{ runId: "run-1", sessionId: null, engine: "omp", seq: 1, kind: "session", data: SID }],
      deps(),
    );

    expect(vi.mocked(ipc.rememberSessionEffort)).toHaveBeenCalledWith("omp", SID, "high");
  });
});

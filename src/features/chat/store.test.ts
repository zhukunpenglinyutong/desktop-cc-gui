import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SessionPage } from "@/lib/ipc";
import { pluginBus, SESSION_ACTIVATED_TOPIC } from "@/features/plugins/runtime/events";
import { COMPACT_SUMMARY_ROLE } from "./internal-rows";
import { useChatStore } from "./store";
import { OPEN_TABS_KEY } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";
import { handleEngineEvents } from "./store/engine-events";
import { registerSessionHooks } from "@/features/plugins/runtime/hooks";
import { getConversationModeState } from "@/features/plugins/conversation/state";

describe("thinking preferences during startup", () => {
  beforeEach(resetStore);

  it.each([true, false])("keeps a newer default of %s while the engine list is loading", async (value) => {
    const engines = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngines>>>();
    vi.mocked(ipc.listEngines).mockReturnValueOnce(engines.promise);
    vi.mocked(ipc.getAppSettings).mockResolvedValueOnce({
      ...await ipc.getAppSettings(), thinkingDefaultCollapsed: !value, thinkingAutoCollapse: false,
    });
    useChatStore.setState({ thinkingDefaultCollapsed: false, thinkingAutoCollapse: true });
    const ready = useChatStore.getState().init();
    useChatStore.getState().setThinkingDefaultCollapsed(true);
    useChatStore.getState().setThinkingDefaultCollapsed(value);
    engines.resolve([]);
    await ready;
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(value);
    expect(useChatStore.getState().thinkingAutoCollapse).toBe(false);
  });

  it("loads the saved default while keeping a newer end-of-turn preference", async () => {
    vi.mocked(ipc.getAppSettings).mockResolvedValueOnce({
      ...await ipc.getAppSettings(), thinkingDefaultCollapsed: true, thinkingAutoCollapse: true,
    });
    useChatStore.setState({ thinkingDefaultCollapsed: false, thinkingAutoCollapse: true });
    const ready = useChatStore.getState().init();
    useChatStore.getState().setThinkingAutoCollapse(false);
    await ready;
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(true);
    expect(useChatStore.getState().thinkingAutoCollapse).toBe(false);
  });
});

describe("joining a running session during history loading", () => {
  beforeEach(resetStore);

  it.each([
    [false, "done"], [true, "done"], [false, "error"], [true, "error"],
  ] as const)("keeps the new turn's matching prefix after compaction (model update=%s, terminal=%s)", async (updateModel, terminal) => {
    const event = { engine: "claude", sessionId: "review", runId: "r1644" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession("claude", "review", WS);

    handleEngineEvents([{ ...event, seq: 1, kind: "delta", data: "OK" }], engineDeps());
    page.resolve({
      messages: [
        { role: "user", text: "第一问", seq: 1, ts: null },
        { role: "assistant", text: "OK", seq: 2, ts: null, model: "old", durationMs: 1234 },
        { role: "__compact_summary__", text: "上轮已压缩", seq: 3, ts: null },
      ],
      nextBefore: null,
      subagentHistory: [],
    });
    await loading;
    if (updateModel) handleEngineEvents([{ ...event, seq: 2, kind: "model", data: "new" }], engineDeps());
    handleEngineEvents([
      { ...event, seq: 3, kind: "delta", data: "，第二问已完成🙂" },
      { ...event, seq: 4, kind: terminal, data: terminal === "done" ? { usage: null } : "request failed" },
    ], engineDeps());
    const rows = useChatStore.getState().bySession["claude/review"].messages;
    expect(rows.map(m => m.text)).toEqual(["第一问", "OK", "上轮已压缩", "OK，第二问已完成🙂"]);
    expect(rows[1]).toMatchObject({ model: "old", durationMs: 1234 });
    expect(rows.map(m => m.seq)).toEqual([1, 2, 3, 4]);
    if (updateModel) expect(rows[3].model).toBe("new");
  });

  it("keeps both live channels after a late plan and consecutive compactions", async () => {
    const event = { engine: "omp", sessionId: "two-channels", runId: "interleaved" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    vi.mocked(ipc.listPlanReviews).mockResolvedValueOnce([{
      ...event, runId: "older", planId: "prior", revision: 1, workspacePath: WS,
      title: "Plan", content: "Plan", contentHash: "hash", complete: true, reviewKind: "next_turn",
      nativePlanId: null, execPermission: "auto", status: "approved", execution: "not_started",
      decisionIntentAt: null, appliedAt: null, createdAt: 1, updatedAt: 1, supersededBy: null,
    }]);
    const loading = useChatStore.getState().selectSession("omp", event.sessionId, WS);
    handleEngineEvents([
      { ...event, seq: 1, kind: "thinking", data: "想" },
      { ...event, seq: 2, kind: "delta", data: "OK" },
    ], engineDeps());
    page.resolve({
      messages: [
        { role: "thinking", text: "想", seq: 11, ts: null },
        { role: "assistant", text: "OK", seq: 12, ts: null },
        { role: COMPACT_SUMMARY_ROLE, text: "", seq: 13, ts: null },
        { role: COMPACT_SUMMARY_ROLE, text: "摘要", seq: 14, ts: null },
      ],
      nextBefore: null, subagentHistory: [],
    });
    await loading;
    handleEngineEvents([
      { ...event, seq: 3, kind: "delta", data: "🙂" },
      { ...event, seq: 4, kind: "thinking", data: "法" },
      { ...event, seq: 5, kind: "done", data: { usage: null } },
    ], engineDeps());
    const rows = useChatStore.getState().bySession["omp/two-channels"].messages;
    expect(rows.filter(m => !m.planReview).map(m => m.text)).toEqual(["想", "OK", "", "摘要", "想法", "OK🙂"]);
    expect(rows.map(m => m.seq)).toEqual([11, 12, 13, 14, 15, 16, 17]);
    expect(rows.some(m => m.live)).toBe(false);
  });

  it.each(["before", "after"])("pairs parallel receipts arriving %s the history page by id", async (order) => {
    const event = { engine: "pi", sessionId: "mid-join", runId: "mid-join-" + order };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession("pi", event.sessionId, WS);
    const receipt = (seq: number, toolCallId: string, result: unknown) => ({
      ...event, seq, kind: "message" as const, data: {
        role: "tool", patch: true, text: "edit", toolCallId, result,
      },
    });
    const failed = { text: "Validation failed", isError: true };
    const receipts = [
      receipt(1, "call-2", "ok"),
      receipt(2, "call-1", failed),
      receipt(3, "call-1", failed),
      receipt(4, "unknown", { isError: true }),
    ];
    if (order === "before") handleEngineEvents(receipts, engineDeps());
    page.resolve({
      messages: [
        { role: "user", text: "编辑", seq: 1, ts: null },
        ...["a.md", "b.md", "c.md"].map((path, i) => ({
          role: "tool", text: "edit", path, args: { path }, seq: i + 2, ts: null, toolCallId: "call-" + (i + 1),
        })),
        { role: "tool", text: "edit", path: "legacy.md", seq: 5, ts: null },
      ],
      nextBefore: null,
      subagentHistory: [],
    });
    await loading;
    if (order === "after") handleEngineEvents(receipts, engineDeps());
    handleEngineEvents([{ ...event, seq: 5, kind: "done", data: { usage: null } }], engineDeps());
    const rows = useChatStore.getState().bySession["pi/mid-join"].messages;
    expect(rows.map(m => m.result)).toEqual([undefined, failed, "ok", undefined, undefined]);
  });
});

describe("per-session composer selection", () => {
  beforeEach(resetStore);

  it("switching to an existing session retargets the picker to its engine", async () => {
    useChatStore.setState({ activeEngine: "omp" });
    await useChatStore.getState().selectSession("claude", "s-1", WS);
    expect(useChatStore.getState().activeEngine).toBe("claude");
  });

  it("keeps a pending model choice on its own tab when focus changes during persistence", async () => {
    const state = useChatStore.getState();
    state.startNewChat(WS, "omp");
    const change = state.setModel("omp", "picked-before-switch");
    state.startNewChat(WS + "/second", "omp");
    await change;
    const after = useChatStore.getState();
    expect(after.active?.workspacePath).toBe(WS + "/second");
    expect(after.active?.model).toBeUndefined();
    expect(after.openTabs.find(tab => tab.workspacePath === WS)?.model).toBe("picked-before-switch");
  });

  it("setModel/setEffort stamp the active tab and persist with it", async () => {
    useChatStore.setState({ activeEngine: "omp" });
    useChatStore.getState().startNewChat(WS); // pending omp tab
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    await useChatStore.getState().setEffort("omp", "max");

    const s = useChatStore.getState();
    expect(s.active?.model).toBe("fufei/kimi-k3");
    expect(s.active?.effort).toBe("max");
    // Overrides persist with the tab list (survive restart).
    const persisted = JSON.parse(localStorage.getItem(OPEN_TABS_KEY) ?? "[]");
    expect(persisted[0]).toMatchObject({
      model: "fufei/kimi-k3",
      effort: "max",
    });
  });

  it("re-selecting a session keeps its stamped overrides", async () => {
    useChatStore.setState({ activeEngine: "omp" });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    // Simulate the tab gaining a native session id after the first turn.
    const stamped = { ...useChatStore.getState().active!, sessionId: "s-9" };
    useChatStore.setState({ openTabs: [stamped], active: null });

    await useChatStore.getState().selectSession("omp", "s-9", WS);
    expect(useChatStore.getState().active).toMatchObject({
      model: "fufei/kimi-k3",
    });
  });

  it("send uses the tab override over the engine default", async () => {
    useChatStore.setState({ activeEngine: "omp", models: { omp: "kimi-k3" } });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    await useChatStore.getState().setEffort("omp", "low");

    await useChatStore.getState().send("hi", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({
        engine: "omp",
        model: "fufei/kimi-k3",
        effort: "low",
      }),
    );
  });

  it("a tab without overrides sends with the engine default", async () => {
    useChatStore.setState({ activeEngine: "omp", models: { omp: "kimi-k3" } });
    useChatStore.getState().startNewChat(WS);

    await useChatStore.getState().send("hi", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "kimi-k3", effort: null }),
    );
  });

  it("does not persist pending metadata from a failed draft send on the next run", async () => {
    useChatStore.setState({ activeEngine: "omp", providers: { omp: "default-channel" } });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "picked-model");
    await useChatStore.getState().setEffort("omp", "high");
    const draft = useChatStore.getState().active!;
    useChatStore.setState({
      active: { ...draft, provider: "picked-channel" },
      openTabs: [{ ...draft, provider: "picked-channel" }],
    });
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("launch failed"));
    await useChatStore.getState().send("first", []);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ model: "picked-model", effort: "high", providerId: "picked-channel" }));

    useChatStore.getState().closeTab("omp", null, WS);
    useChatStore.setState({ providers: {} });
    useChatStore.getState().startNewChat(WS, "omp");
    await useChatStore.getState().setModel("omp", "second-model");
    await useChatStore.getState().setEffort("omp", "low");
    const secondDraft = useChatStore.getState().active!;
    useChatStore.setState({
      active: { ...secondDraft, provider: "second-channel" },
      openTabs: [{ ...secondDraft, provider: "second-channel" }],
    });
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "backend-clean-run", sessionId: null });
    await useChatStore.getState().send("second", []);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ model: "second-model", effort: "low", providerId: "second-channel" }));
    handleEngineEvents([{
      engine: "omp", runId: "backend-clean-run", sessionId: null, seq: 1, kind: "session", data: "native-session",
    }], engineDeps());

    expect(useChatStore.getState().bySession["omp/native-session"]).toBeDefined();
    expect(ipc.rememberSessionModel).not.toHaveBeenCalledWith("omp", "native-session", "picked-model");
    expect(ipc.rememberSessionEffort).not.toHaveBeenCalledWith("omp", "native-session", "high");
    expect(ipc.rememberSessionProvider).not.toHaveBeenCalledWith("omp", "native-session", "picked-channel");
    expect(ipc.rememberSessionModel).toHaveBeenCalledWith("omp", "native-session", "second-model");
    expect(ipc.rememberSessionEffort).toHaveBeenCalledWith("omp", "native-session", "low");
    expect(ipc.rememberSessionProvider).toHaveBeenCalledWith("omp", "native-session", "second-channel");
  });

  it("retargeting a pending tab to another engine drops the old overrides", async () => {
    useChatStore.setState({ activeEngine: "omp" });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    await useChatStore.getState().setEffort("omp", "max");

    useChatStore.getState().setActiveEngine("claude");
    const s = useChatStore.getState();
    expect(s.active?.engine).toBe("claude");
    expect(s.active?.model).toBeUndefined();
    expect(s.active?.effort).toBeUndefined();
  });

  it("announces the picker switch to plugins only when the tab actually retargets", () => {
    const seen: unknown[] = [];
    const dispose = pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) => seen.push(data));
    try {
      useChatStore.setState({ activeEngine: "omp" });
      useChatStore.getState().startNewChat(WS);

      useChatStore.getState().setActiveEngine("claude");
      expect(seen.at(-1)).toEqual({
        engine: "claude",
        sessionId: null,
        provider: null,
        model: null,
      });

      // 已经是该引擎：不重复广播（避免插件被无意义的重复事件打扰）
      const afterRetarget = seen.length;
      useChatStore.getState().setActiveEngine("claude");
      expect(seen.length).toBe(afterRetarget);
    } finally {
      dispose();
    }
  });

  it("keeps the session lifecycle open while its conversation mode blocks closing", async () => {
    const tab = { engine: "claude", sessionId: "mode-locked", workspacePath: WS };
    const key = "claude/mode-locked";
    const contributions = { [key]: { remembered: {}, resets: {}, overflowed: false } };
    useChatStore.setState({ active: tab, openTabs: [tab], sessionContributions: contributions });
    const modes = getConversationModeState();
    const identity = modes.identity(key, WS, false);
    modes.setExitBlocked(identity, "test.mode", true);
    const closed = vi.fn();
    const dispose = registerSessionHooks("test.mode-close", { onClosed: closed });
    try {
      useChatStore.getState().closeTab(tab.engine, tab.sessionId, WS);
      await Promise.resolve();
      expect(useChatStore.getState().openTabs).toEqual([tab]);
      expect(useChatStore.getState().sessionContributions).toEqual(contributions);
      expect(closed).not.toHaveBeenCalled();

      modes.setExitBlocked(identity, "test.mode", false);
      useChatStore.getState().closeTab(tab.engine, tab.sessionId, WS);
      await Promise.resolve();
      expect(useChatStore.getState().openTabs).toEqual([]);
      expect(useChatStore.getState().sessionContributions).toEqual({});
      expect(closed).toHaveBeenCalledTimes(1);
      expect(closed).toHaveBeenCalledWith(expect.objectContaining({ engine: tab.engine, sessionId: tab.sessionId }));
    } finally {
      modes.setExitBlocked(identity, "test.mode", false);
      modes.exit(identity);
      dispose();
    }
  });
});
describe("model selection is per session", () => {
  beforeEach(resetStore);

  const sess = (id: string) => ({
    engine: "omp",
    sessionId: id,
    workspacePath: WS,
  });

  it("picking a model inside a session leaves the engine default alone", async () => {
    // Two sessions of the SAME CLI: the complaint is that choosing a model in
    // one changed the other, because the pick was written as the engine-wide
    // default.
    const a = sess("s-a");
    const b = sess("s-b");
    useChatStore.setState({ activeEngine: "omp", openTabs: [a, b], active: a });

    await useChatStore.getState().setModel("omp", "deepseek-v4-flash");

    expect(useChatStore.getState().models.omp).toBe("kimi-k3");
    const tabA = useChatStore.getState().openTabs.find((t) => t.sessionId === "s-a");
    const tabB = useChatStore.getState().openTabs.find((t) => t.sessionId === "s-b");
    expect(tabA?.model).toBe("deepseek-v4-flash");
    expect(tabB?.model).toBeUndefined();
  });

  it("a pending new chat still edits the engine default", async () => {
    // The starting choice for future conversations is made on a new-chat tab.
    useChatStore.setState({ activeEngine: "omp", openTabs: [], active: null });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "glm-5.3-flash");

    expect(useChatStore.getState().models.omp).toBe("glm-5.3-flash");
    // and the pending tab carries it too
    expect(useChatStore.getState().active?.model).toBe("glm-5.3-flash");
  });

  it("continues a session on the model that session last requested", async () => {
    const a = sess("s-a");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [a],
      active: a,
      models: { omp: "kimi-k3" },
      bySession: {
        "omp/s-a": {
          ...EMPTY_SESSION,
          requestedModel: "glm-5.3-flash",
          messages: [
            { seq: 1, role: "assistant", text: "hi", ts: null, model: "glm-5.3-flash" },
          ],
        },
      },
    });

    await useChatStore.getState().send("next", []);

    // Not the engine default: the conversation keeps its own model.
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "glm-5.3-flash" }),
    );
  });

  it("prefers the session's reported model over its history", async () => {
    const a = sess("s-a");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [a],
      active: a,
      models: { omp: "kimi-k3" },
      bySession: {
        "omp/s-a": {
          ...EMPTY_SESSION,
          activeModel: "gpt-5.6-luna",
          requestedModel: "gpt-5.6-luna",
          messages: [
            { seq: 1, role: "assistant", text: "hi", ts: null, model: "glm-5.3-flash" },
          ],
        },
      },
    });

    await useChatStore.getState().send("next", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "gpt-5.6-luna" }),
    );
  });

  it("an explicit per-session pick wins over the reported model", async () => {
    const a = sess("s-a");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [{ ...a, model: "claude-opus-5" }],
      active: { ...a, model: "claude-opus-5" },
      models: { omp: "kimi-k3" },
      bySession: {
        "omp/s-a": { ...EMPTY_SESSION, activeModel: "gpt-5.6-luna", requestedModel: "gpt-5.6-luna" },
      },
    });

    await useChatStore.getState().send("next", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "claude-opus-5" }),
    );
  });
  it("keeps an existing session's effort out of the engine default and sibling sessions", async () => {
    const a = sess("s-a");
    const b = sess("s-b");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [a, b],
      active: a,
      efforts: { omp: "medium" },
    });

    await useChatStore.getState().setEffort("omp", "max");

    expect(useChatStore.getState().efforts.omp).toBe("medium");
    expect(vi.mocked(ipc.rememberSessionEffort)).toHaveBeenCalledWith(
      "omp",
      "s-a",
      "max",
    );
    useChatStore.setState({ active: b });
    await useChatStore.getState().send("next", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenLastCalledWith(
      expect.objectContaining({ effort: "medium" }),
    );
  });

  it("ignores a stale persisted tab effort for a native session", async () => {
    const stale = { ...sess("s-a"), effort: "max" as const };
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [stale],
      active: stale,
      efforts: { omp: "medium" },
      bySession: {
        "omp/s-a": { ...EMPTY_SESSION, activeEffort: "low" },
      },
    });

    await useChatStore.getState().send("next", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ effort: "low" }),
    );
  });
});
describe("workspace default engine", () => {
  beforeEach(() => {
    resetStore();
    useChatStore.setState({
      workspaces: [{ id: "a", path: WS, name: "a", groupId: null, sortOrder: null, lastOpenedAt: null }],
      engines: [{ id: "codex", enabled: true, available: true, supportsImages: true, permissions: [] }],
      workspaceDefaultEngines: { a: "codex" },
    });
  });

  it("publishes workspaces with their preferences when settings load slowly", async () => {
    const { workspaces, engines } = useChatStore.getState();
    useChatStore.setState({ workspaces: [], engines: [], workspaceDefaultEngines: {} });
    const settings = Promise.withResolvers<Awaited<ReturnType<typeof ipc.getAppSettings>>>();
    vi.mocked(ipc.getAppSettings).mockReturnValueOnce(settings.promise);
    vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce(workspaces);
    vi.mocked(ipc.listEngines).mockResolvedValueOnce(engines);
    const unsubscribe = useChatStore.subscribe((state, previous) => {
      if (state.workspaces.length && !previous.workspaces.length) state.startNewChat(WS);
    });
    try {
      const initialization = useChatStore.getState().init();
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(useChatStore.getState().workspaces).toEqual([]);
      settings.resolve({ ...await ipc.getAppSettings(), workspaceDefaultEngines: { a: "codex" } });
      await initialization;
      expect(useChatStore.getState().active?.engine).toBe("codex");
      await useChatStore.getState().send("hello", []);
      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ engine: "codex" }));
    } finally {
      unsubscribe();
    }
  });

  it("uses the workspace engine for the pending tab, picker and first send", async () => {
    const store = useChatStore.getState();
    store.startNewChat(WS);
    store.startNewChat(WS);
    expect(useChatStore.getState()).toMatchObject({
      activeEngine: "codex",
      openTabs: [{ engine: "codex", sessionId: null, workspacePath: WS }],
    });
    await store.send("hello", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ engine: "codex" }));
  });

  it.each(["workspace", "override", "picker"])("tracks a runtime switch only for the picker (%s)", (source) => {
    useChatStore.setState({
      active: { engine: "claude", sessionId: "old-session", workspacePath: WS },
      activeEngine: source === "picker" ? "codex" : "claude",
      workspaceDefaultEngines: source === "workspace" ? { a: "codex" } : {},
    });
    useChatStore.getState().startNewChat(WS, source === "override" ? "codex" : undefined);
    const state = useChatStore.getState();
    expect(state.active?.engine).toBe("codex");
    if (source === "picker") {
      expect(state.pendingRuntimeSwitch).toMatchObject({ sourceSessionId: "old-session", targetEngine: "codex" });
    } else {
      expect(state.pendingRuntimeSwitch).toBeNull();
    }
  });

  it("keeps workspaces independent and permits a one-time override", () => {
    const store = useChatStore.getState();
    const workspace = store.workspaces[0]!;
    useChatStore.setState({
      workspaces: [workspace, { ...workspace, id: "b", path: "/other" }],
      workspaceDefaultEngines: { a: "codex", b: "claude" },
      engines: [...store.engines, { ...store.engines[0]!, id: "claude" }],
    });
    store.startNewChat(WS);
    expect(useChatStore.getState().active?.engine).toBe("codex");
    store.startNewChat("/other");
    expect(useChatStore.getState().active?.engine).toBe("claude");
    store.startNewChat(WS, "claude");
    expect(useChatStore.getState().active?.engine).toBe("claude");
    expect(useChatStore.getState().workspaceDefaultEngines).toEqual({ a: "codex", b: "claude" });
    store.startNewChat(WS);
    expect(useChatStore.getState().active?.engine).toBe("codex");
  });

  it.each([
    [false, true, null, false],
    [true, false, null, false],
    [true, false, ["codex"], true],
    [false, false, ["codex"], false],
    [true, true, [], false],
  ] as const)("checks availability for enabled=%s, installed=%s, delegated=%j", (enabled, available, delegated, accepted) => {
    const store = useChatStore.getState();
    useChatStore.setState({ engines: [{ ...store.engines[0]!, enabled, available }] });
    window.__ccguiWorkspaceUI!.registerHooks({
      allowedEngines: () => delegated === null ? null : [...delegated],
      labelSuffix: () => null,
    });
    try {
      store.startNewChat(WS);
      const next = useChatStore.getState();
      expect(next.active?.engine ?? null).toBe(accepted ? "codex" : null);
      expect(next.unavailableNewChat?.engine ?? null).toBe(accepted ? null : "codex");
      expect(next.workspaceDefaultEngines).toEqual({ a: "codex" });
      expect(ipc.sendMessage).not.toHaveBeenCalled();
    } finally {
      window.__ccguiWorkspaceUI!.registerHooks(null);
    }
  });

  it("runs new-chat cleanup only when creation succeeds", () => {
    const store = useChatStore.getState();
    const onOpened = vi.fn();
    useChatStore.setState({ engines: [] });
    store.startNewChat(WS, undefined, onOpened);
    expect(onOpened).not.toHaveBeenCalled();
    store.dismissUnavailableNewChat();
    expect(onOpened).not.toHaveBeenCalled();

    store.startNewChat(WS, undefined, onOpened);
    const request = useChatStore.getState().unavailableNewChat;
    store.startNewChat(WS, "claude", request?.onOpened);
    expect(onOpened).toHaveBeenCalledTimes(1);
  });

  it("keeps the previous tab and draft when the default cannot be used", () => {
    const store = useChatStore.getState();
    store.startNewChat("/other");
    const previous = useChatStore.getState().active;
    useChatStore.setState({ engines: [], drafts: { untouched: "draft" } });
    store.startNewChat(WS);
    expect(useChatStore.getState()).toMatchObject({
      active: previous,
      drafts: { untouched: "draft" },
      unavailableNewChat: { workspacePath: WS, engine: "codex" },
    });
    store.dismissUnavailableNewChat();
    expect(useChatStore.getState().active).toBe(previous);
  });

  it("lets a picker change on an established chat win over the default in that workspace only", () => {
    const codex = useChatStore.getState().engines[0]!;
    const established = (workspacePath: string) => ({
      active: { engine: "claude", sessionId: "old-session", workspacePath },
      activeEngine: "gemini",
    });
    useChatStore.setState({
      ...established(WS),
      engines: [codex, { ...codex, id: "claude" }, { ...codex, id: "gemini" }],
    });
    useChatStore.getState().startNewChat(WS);
    expect(useChatStore.getState().active?.engine).toBe("gemini");
    expect(useChatStore.getState().pendingRuntimeSwitch).toMatchObject({
      sourceSessionId: "old-session",
      targetEngine: "gemini",
    });

    useChatStore.setState({ ...established("/other"), pendingRuntimeSwitch: null });
    useChatStore.getState().startNewChat(WS);
    expect(useChatStore.getState().active?.engine).toBe("codex");
    expect(useChatStore.getState().pendingRuntimeSwitch).toBeNull();
  });

  it("keeps the first request's cleanup when the dialog is requested again", () => {
    const store = useChatStore.getState();
    const first = vi.fn();
    const second = vi.fn();
    useChatStore.setState({ engines: [] });
    store.startNewChat(WS, undefined, first);
    store.startNewChat(WS, undefined, second);
    store.startNewChat(WS, "claude", useChatStore.getState().unavailableNewChat?.onOpened);
    expect(first).toHaveBeenCalledTimes(1);
    expect(second).not.toHaveBeenCalled();
  });

  it("runs the open callback before the new tab activates", () => {
    let activeDuringCallback: unknown = "unset";
    useChatStore.getState().startNewChat(WS, undefined, () => {
      activeDuringCallback = useChatStore.getState().active;
    });
    expect(activeDuringCallback).toBeNull();
    expect(useChatStore.getState().active?.engine).toBe("codex");
  });
});

describe("selectSession tab-switch stability", () => {
  it("preserves openTabs and stored tab references when switching between open tabs", async () => {
    const tabA = { engine: "codex", sessionId: "s-a", workspacePath: "/ws" };
    const tabB = { engine: "codex", sessionId: "s-b", workspacePath: "/ws" };
    useChatStore.setState({
      openTabs: [tabA, tabB],
      active: tabA,
      activeEngine: "codex",
      restoredSessionKeys: { "codex/s-a": true, "codex/s-b": true },
      bySession: {
        "codex/s-a": {
          ...EMPTY_SESSION,
          messages: [{ seq: 1, role: "user", text: "hi A", ts: null }],
        },
        "codex/s-b": {
          ...EMPTY_SESSION,
          messages: [{ seq: 1, role: "user", text: "hi B", ts: null }],
        },
      },
    });
    const openTabsBefore = useChatStore.getState().openTabs;
    await useChatStore.getState().selectSession("codex", "s-b", "/ws");
    expect(useChatStore.getState().openTabs).toBe(openTabsBefore);
    expect(useChatStore.getState().active).toBe(tabB);
  });
});

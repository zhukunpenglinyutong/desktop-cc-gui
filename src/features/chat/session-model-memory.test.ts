import { conversationIpc } from "./chat-ipc-test-fixture";
import { deps as turnDeps, resetTurn } from "./chat-turn-test-fixture";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { useComposerActions } from "./components/use-composer-actions";
import { setPluginSessionEffort, useChatStore } from "./store";
import { handleEngineEvents, type EngineEventDeps } from "./store/engine-events";
import { OPEN_TABS_KEY, PERMISSION_PREF_KEY, persistTabs, readPersistedTabs, sessionKey } from "./store/persistence";
import { restoreCodexPermission, tabPermission } from "./store/permissions";
import { EMPTY_SESSION, flushPendingStreams, hasUnackedSend, resolveSessionModel, resolveSessionEffort, runRouting, settledRuns } from "./store/stream";
import { turnStartIndex } from "./internal-rows";

// Deliver done through the same queue handler that owns the store's pending sends.
const queueHandler = vi.hoisted(() => ({} as Pick<EngineEventDeps, "drainQueue">));
vi.mock("./store/messaging", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./store/messaging")>();
  return {
    ...actual,
    createMessagingActions(input: Parameters<typeof actual.createMessagingActions>[0]) {
      const actions = actual.createMessagingActions(input);
      queueHandler.drainQueue = actions.drainQueue;
      return actions;
    },
  };
});
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/platform")>(),
  isWeb: false,
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    ...conversationIpc(),
    getCliConfig: vi.fn(async () => ({ codex: { providers: { A: {}, B: {}, "plugin-provider": {} } } })),
    isSessionEffortPending: vi.fn(() => false),
    rememberSessionProvider: vi.fn(async () => {}),
    listEngineModels: vi.fn(),
    steerCodexTurn: vi.fn(),
    listWorkspaces: vi.fn(),
    addWorkspace: vi.fn(),
    removeWorkspace: vi.fn(async () => {}),
  },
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
  return { ...turnDeps(), drainQueue: queueHandler.drainQueue };
}

describe("a session's provider and model memory", () => {
  beforeEach(() => {
    settledRuns.clear();
    vi.mocked(ipc.sendMessage).mockReset();
    resetTurn({
      workspaces: [],
      sessions: [],
      engines: [],
      providers: {},
      drafts: {},
      composerAttachments: {},
      nextChatModel: undefined,
      models: { omp: "千刀哥-cc/claude-opus-5" },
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

  describe("Codex permissions when reopening sessions from history", () => {
    const store = useChatStore.getState;
    const modes = ["manual", "plan", "bypass", "auto"] as const;
    const history = { ...meta("gpt-6.3-astra"), engine: "codex" };
    const other = "D:/other";

    beforeEach(() => {
      useChatStore.setState({
        activeEngine: "codex", permission: "auto", sessions: [history],
        models: { codex: "gpt-6.3-astra" }, efforts: { codex: "high" },
        engines: [{
          id: "codex", available: true, enabled: true, supportsImages: true,
          supportsComputerUse: true, permissions: [...modes],
        }],
      });
    });

    function displayedPermission() {
      return tabPermission("codex", store().active, store().permission);
    }

    async function reopenFromHistory() {
      store().closeTab("codex", SID, WS);
      expect(store().openTabs).toHaveLength(0);
      await store().selectSession("codex", SID, WS);
    }

    async function expectPermissionAndSend(
      permission: typeof modes[number], workspacePath = WS, sessionId: string | null = SID,
    ) {
      const target = { engine: "codex", sessionId, workspacePath };
      expect(store().active).toMatchObject(target);
      expect.soft(displayedPermission()).toBe(permission);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "continue-run", sessionId });
      await store().send("continue", []);
      expect(vi.mocked(ipc.sendMessage).mock.lastCall?.[0]).toMatchObject({
        ...target, prompt: "continue", permission,
      });
    }

    it.each(modes)("keeps explicit %s when reopening a session restored only from openTabs", async permission => {
      const tab = { engine: "codex", sessionId: SID, workspacePath: WS, permission };
      localStorage.setItem(OPEN_TABS_KEY, JSON.stringify([tab]));
      const openTabs = readPersistedTabs().map(restoreCodexPermission);
      useChatStore.setState({ openTabs });
      await store().selectSession("codex", SID, WS);
      expect(store().active).toMatchObject(tab);

      await reopenFromHistory();
      expect(store().active?.permission).toBe(permission);
      await expectPermissionAndSend(permission);
    });

    it.each(modes)("displays and sends %s after closing and reopening", async permission => {
      await store().selectSession("codex", SID, WS);
      store().setPermission(permission);
      await reopenFromHistory();
      await expectPermissionAndSend(permission);
    });

    it.each([
      [WS, "manual"], [other, "bypass"],
    ] as const)("isolates the same session id in %s", async (workspacePath, permission) => {
      useChatStore.setState({ sessions: [history, { ...history, workspacePath: other, filePath: "other.jsonl" }] });
      await store().selectSession("codex", SID, WS);
      store().setPermission("manual");
      store().closeTab("codex", SID, WS);
      await store().selectSession("codex", SID, other);
      expect(displayedPermission()).toBe("auto");
      store().setPermission("bypass");
      store().closeTab("codex", SID, other);
      await store().selectSession("codex", SID, workspacePath);
      await expectPermissionAndSend(permission, workspacePath);
    });

    it("remembers switching back to auto after reopening a bypass session", async () => {
      await store().selectSession("codex", SID, WS);
      store().setPermission("bypass");
      await reopenFromHistory();
      expect.soft(displayedPermission()).toBe("bypass");
      store().setPermission("auto");
      await reopenFromHistory();
      await expectPermissionAndSend("auto");
    });

    it.each(["session", "draft"])("starts a fresh draft without the closed %s's permission", async source => {
      if (source === "session") await store().selectSession("codex", SID, WS);
      else store().startNewChat(WS, "codex");
      store().setPermission("bypass");
      expect(displayedPermission()).toBe("bypass");
      store().closeTab("codex", source === "session" ? SID : null, WS);
      store().startNewChat(WS, "codex");
      await expectPermissionAndSend("auto", WS, null);
    });

    it.each(["ack", "event"])("restores a draft's plan after acquiring its native id by %s", async path => {
      useChatStore.setState({ sessions: [] });
      store().startNewChat(WS, "codex");
      store().setPermission("plan");
      const runId = "draft-run";
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: path === "ack" ? SID : null });
      await store().send("draft", []);
      if (path === "event") {
        handleEngineEvents([{ runId, engine: "codex", sessionId: null, seq: 1, kind: "session", data: SID }], deps());
      }
      expect(store().active).toMatchObject({ sessionId: SID, permission: "plan" });
      handleEngineEvents([{ runId, engine: "codex", sessionId: SID, seq: 2, kind: "done", data: { usage: null } }], deps());
      await reopenFromHistory();
      await expectPermissionAndSend("plan");
    });

    it.each(["manual", "auto"] as const)("applies another window's %s and never overwrites it on close", async mode => {
      await store().selectSession("codex", SID, WS);
      store().setPermission("bypass");
      const key = "ccgui-next.codexPermission:v1:" + JSON.stringify([WS, SID]);
      localStorage.setItem(key, mode);
      window.dispatchEvent(new StorageEvent("storage", { key, oldValue: "bypass", newValue: mode }));
      expect(displayedPermission()).toBe(mode);
      expect(store().openTabs[0].permission).toBe(mode);
      await reopenFromHistory();
      await expectPermissionAndSend(mode);
    });

    it("closing a stale view before the storage event cannot restore full access", async () => {
      await store().selectSession("codex", SID, WS);
      store().setPermission("bypass");
      const key = "ccgui-next.codexPermission:v1:" + JSON.stringify([WS, SID]);
      localStorage.setItem(key, "manual");
      await reopenFromHistory();
      await expectPermissionAndSend("manual");
    });

    it("cannot recreate a removed workspace's permission during a slow list refresh", async () => {
      const workspace = { id: "demo", path: WS, name: "demo", lastOpenedAt: null, sortOrder: null, groupId: null };
      useChatStore.setState({ workspaces: [workspace] });
      await store().selectSession("codex", SID, WS);
      store().setPermission("bypass");
      const list = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listWorkspaces>>>();
      vi.mocked(ipc.listWorkspaces).mockReturnValueOnce(list.promise);
      const removing = store().removeWorkspace(workspace.id);
      await vi.waitFor(() => expect(ipc.listWorkspaces).toHaveBeenCalled());
      store().closeTab("codex", SID, WS);
      list.resolve([]);
      await removing;
      useChatStore.setState({ workspaces: [workspace] });
      await store().selectSession("codex", SID, WS);
      await expectPermissionAndSend("auto");
    });

    it("opens history without a saved permission in auto mode", async () => {
      localStorage.setItem(PERMISSION_PREF_KEY, "manual");
      useChatStore.setState({ permission: "manual" });
      await store().selectSession("codex", SID, WS);
      await expectPermissionAndSend("auto");
    });

    it("requires an explicit retry with the reduced permission after a pending draft closes", async () => {
      useChatStore.setState({ sessions: [] });
      store().startNewChat(WS, "codex");
      store().setPermission("bypass");
      await store().setEffort("codex", "persistent");
      const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngineModels>>>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "early-close", sessionId: SID });
      const sending = store().send("first", []);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalled());
      store().setPermission("manual");
      store().closeTab("codex", null, WS);
      pending.resolve({
        models: [{ id: "gpt-6.3-astra", provider: "codex" }], authoritative: true,
        supportedReasoningEfforts: { "gpt-6.3-astra": ["persistent"] },
      });
      expect(await sending).toBe(false);
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      store().startNewChat(WS, "codex");
      expect(displayedPermission()).toBe("manual");
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      await store().send("first", []);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ permission: "manual" }));
      useChatStore.setState({ sessions: [history] });
      await store().selectSession("codex", SID, WS);
      expect(displayedPermission()).toBe("manual");
    });

    it.each([
      { close: "before ACK", idFrom: "ACK" },
      { close: "before ACK", idFrom: "session event" },
      { close: "after ACK", idFrom: "session event" },
    ])("restores read-only from history after closing $close (id from $idFrom)", async ({ close, idFrom }) => {
      useChatStore.setState({ sessions: [] });
      store().startNewChat(WS, "codex");
      store().setPermission("manual");
      const launch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
      const sending = store().send("first", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
        prompt: "first", sessionId: null, workspacePath: WS, permission: "manual",
      })));
      const runId = "closed-draft";
      if (close === "before ACK") store().closeTab("codex", null, WS);
      launch.resolve({ runId, sessionId: idFrom === "ACK" ? SID : null });
      await sending;
      if (close === "after ACK") store().closeTab("codex", null, WS);
      if (idFrom === "session event") {
        handleEngineEvents([{ runId, engine: "codex", sessionId: null, seq: 1, kind: "session", data: SID }], deps());
      }
      handleEngineEvents([{ runId, engine: "codex", sessionId: SID, seq: 2, kind: "done", data: { usage: null } }], deps());
      expect(store().openTabs).toHaveLength(0);
      useChatStore.setState({ sessions: [history] });
      await store().selectSession("codex", SID, WS);
      await expectPermissionAndSend("manual");
    });

    it.each([WS, other])("removes both tabs on deletion and reopens the reused id in %s with auto", async path => {
      useChatStore.setState({ sessions: [history, { ...history, workspacePath: other, filePath: "other.jsonl" }] });
      await store().selectSession("codex", SID, WS);
      store().setPermission("manual");
      const first = store().active!;
      await store().selectSession("codex", SID, other);
      expect(store().active).toEqual(first);
      store().closeTab("codex", SID, WS);
      await store().selectSession("codex", SID, other);
      store().setPermission("bypass");
      // A saved layout can still contain both workspaces for this native ID.
      useChatStore.setState({ openTabs: [first, store().active!] });
      expect(store().openTabs.map(tab => tab.workspacePath)).toEqual([WS, other]);

      await store().deleteSession("codex", SID);
      expect(ipc.deleteSession).not.toHaveBeenCalled();
      expect(store().actionError).toBe(i18n.t("chat.sessionDeleteTargetChanged"));
      useChatStore.setState({ sessions: [history] });
      await store().deleteSession("codex", SID);
      expect(ipc.deleteSession).toHaveBeenCalledExactlyOnceWith("codex", SID);
      expect.soft(store().openTabs).toHaveLength(0);
      expect.soft(store().active).toBeNull();
      expect.soft(readPersistedTabs()).toHaveLength(0);
      useChatStore.setState({ sessions: [{ ...history, workspacePath: path }] });
      await store().selectSession("codex", SID, path);
      await expectPermissionAndSend("auto", path);
    });

    it("persists the remaining session tab when removing and re-adding the active workspace", async () => {
      const workspace = { id: "demo", path: WS, name: "demo", lastOpenedAt: null, sortOrder: null, groupId: null };
      const retained = { ...workspace, id: "other", name: "other", path: other };
      const remaining = { engine: "codex", sessionId: "other-session", workspacePath: other };
      useChatStore.setState({ workspaces: [workspace, retained], sessions: [history, { ...history, ...remaining }] });
      await store().selectSession("codex", remaining.sessionId, other);
      store().setPermission("manual");
      await store().selectSession("codex", SID, WS);
      store().setPermission("bypass");
      expect(readPersistedTabs()).toHaveLength(2);

      vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([retained]);
      await store().removeWorkspace(workspace.id);
      expect(store().active).toMatchObject(remaining);
      expect(store().openTabs).toMatchObject([{ ...remaining, permission: "manual" }]);
      expect.soft(readPersistedTabs()).toMatchObject([{ ...remaining, permission: "manual" }]);

      vi.mocked(ipc.addWorkspace).mockResolvedValueOnce(workspace);
      vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([retained, workspace]);
      expect(await store().addWorkspaces([WS, WS])).toEqual([WS]);
      expect(ipc.addWorkspace).toHaveBeenCalledExactlyOnceWith(WS);
      await store().selectSession("codex", SID, WS);
      await store().selectSession("codex", SID, WS);
      expect(store().openTabs).toHaveLength(2);
      expect(readPersistedTabs()).toMatchObject([
        { ...remaining, permission: "manual" },
        { workspacePath: WS, sessionId: SID, permission: "auto" },
      ]);
      await expectPermissionAndSend("auto");
    });

    it("forgets a deleted session's permission when its id is reused", async () => {
      await store().selectSession("codex", SID, WS);
      store().setPermission("bypass");
      store().closeTab("codex", SID, WS);
      await store().deleteSession("codex", SID);
      expect(ipc.deleteSession).toHaveBeenCalledWith("codex", SID);
      expect(store().sessions).toHaveLength(0);
      useChatStore.setState({ sessions: [history] });
      await store().selectSession("codex", SID, WS);
      await expectPermissionAndSend("auto");
    });

    it.each([
      ["focusTab", "manual"], ["focusTab", "plan"],
      ["startNewChat", "manual"], ["startNewChat", "plan"],
    ] as const)("reopens a read-only draft via %s and adopts the session with %s", async (reopen, permission) => {
      useChatStore.setState({ sessions: [] });
      store().startNewChat(WS, "codex");
      store().setPermission("manual");
      const runId = "reopened-draft";
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: null });
      await store().send("first", []);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        prompt: "first", sessionId: null, workspacePath: WS, permission: "manual",
      }));
      store().closeTab("codex", null, WS);
      expect(store().openTabs).toHaveLength(0);

      if (reopen === "focusTab") store().focusTab("codex", null, WS);
      else store().startNewChat(WS, "codex");
      expect(store().active).toMatchObject({ engine: "codex", workspacePath: WS, sessionId: null });
      expect.soft(displayedPermission()).toBe("manual");
      if (permission === "plan") store().setPermission("plan");
      handleEngineEvents([{ runId, engine: "codex", sessionId: null, seq: 1, kind: "session", data: SID }], deps());
      expect(store().openTabs).toMatchObject([{ sessionId: SID, workspacePath: WS, permission }]);
      expect(displayedPermission()).toBe(permission);
      handleEngineEvents([{ runId, engine: "codex", sessionId: SID, seq: 2, kind: "done", data: { usage: null } }], deps());
      await expectPermissionAndSend(permission);
    });
  });

  describe("Codex turns in an existing session", () => {
    const store = useChatStore.getState;
    const key = sessionKey("codex", SID, WS);
    const model = "gpt-6.3-astra";
    const permissionKey = "ccgui-next.codexPermission:v1:" + JSON.stringify([WS, SID]);
    const tab = { engine: "codex", sessionId: SID, workspacePath: WS, model, permission: "manual" as const };
    const catalog = {
      models: [{ id: model, provider: "codex" }], authoritative: true,
      supportedReasoningEfforts: { [model]: ["persistent"] },
    };

    beforeEach(() => {
      useChatStore.setState({
        active: tab, activeEngine: "codex", openTabs: [tab], permission: "auto",
        sessions: [{ ...meta(model, "high"), engine: "codex" }],
        bySession: { [key]: { ...EMPTY_SESSION, activeEffort: "high" } },
        efforts: { codex: "high" }, models: { codex: model },
        engines: [{
          id: "codex", available: true, enabled: true, supportsImages: true,
          supportsComputerUse: true, permissions: ["auto", "manual", "bypass", "plan"],
        }],
      });
      vi.mocked(ipc.listEngineModels).mockResolvedValue(catalog);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "first-run", sessionId: SID });
    });

    describe("supplemental input to a Persistent turn", () => {
      const event = { engine: "codex", sessionId: SID, workspacePath: WS, runId: "first-run" };
      const ready = { ...event, seq: 1, kind: "codex_steer_ready" as const, data: "turn-1" };
      const steer = (text: string, images: string[] = []) => store().trySteer(text, images, store().active!);

      async function start() {
        vi.mocked(ipc.steerCodexTurn).mockReset().mockResolvedValue("accepted");
        vi.mocked(ipc.sendMessage).mockReset().mockImplementation(async request => ({
          runId: request.runId!, sessionId: SID,
        }));
        await store().setEffort("codex", "persistent");
        await store().send("first", []);
        const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
        return { ...ready, runId };
      }

      async function submitDuringTurn(text: string, images: string[] = []) {
        const follow = vi.fn();
        const clearImages = vi.fn();
        let submit!: ReturnType<typeof useComposerActions>["submit"];
        function Composer() {
          submit = useComposerActions({
            active: store().active, sessionKey: key, streaming: true, images,
            clearImages, importImageFiles: vi.fn(), supportsImages: true,
            composerInputRef: { current: null }, prepareFollow: () => follow,
          }).submit;
          return null;
        }
        vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
        const root = createRoot(document.createElement("div"));
        try {
          await act(async () => root.render(createElement(Composer)));
          store().setDraft(key, text);
          await act(async () => submit(text));
          expect(follow).toHaveBeenCalledTimes(1);
          expect(clearImages).toHaveBeenCalledTimes(1);
        } finally {
          await act(async () => root.unmount());
          vi.unstubAllGlobals();
        }
      }

      it("submits directly to the current Persistent turn from the composer", async () => {
        const live = await start();
        handleEngineEvents([live], deps());
        await submitDuringTurn("补充要求", ["note.png"]);
        expect(store().bySession[key].queue).toEqual([]);
        expect(ipc.steerCodexTurn).toHaveBeenCalledExactlyOnceWith({
          runId: live.runId, sessionId: SID, turnId: "turn-1", permission: "manual",
          workspacePath: WS, prompt: "补充要求", imagePaths: ["note.png"],
        });
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
        expect(ipc.interruptSession).not.toHaveBeenCalled();
        expect(store().bySession[key].streaming).toBe(true);
        expect(store().bySession[key].messages.map(row => row.text)).toEqual(["first", "补充要求"]);
        expect(store().drafts[key]).toBeFalsy();
      });

      it("submits to the same turn as soon as Codex confirms the start", async () => {
        const live = await start();
        store().queueMessage("keep queued", [], undefined, tab);
        await submitDuringTurn("补充 1", ["photo.png"]);
        await submitDuringTurn("补充 2");
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
        handleEngineEvents([live, { ...live, seq: 2 }], deps());
        await vi.waitFor(() => expect(ipc.steerCodexTurn).toHaveBeenCalledTimes(2));
        expect(vi.mocked(ipc.steerCodexTurn).mock.calls.map(([v]) => [v.prompt, v.imagePaths, v.turnId]))
          .toEqual([["补充 1", ["photo.png"], live.data], ["补充 2", [], live.data]]);
        expect(store().bySession[key].queue.map(item => item.text)).toEqual(["keep queued"]);
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
        expect(ipc.interruptSession).not.toHaveBeenCalled();
      });

      it("clears the visible queue without discarding startup text and images", async () => {
        const live = await start();
        store().queueMessage("queued first", [], undefined, tab);
        await submitDuringTurn("补充图片", ["photo.png"]);
        store().queueMessage("queued last", [], undefined, tab);
        store().clearQueue(key);
        expect(store().bySession[key].queue).toMatchObject([{ text: "补充图片", images: ["photo.png"] }]);
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
        handleEngineEvents([live, { ...live, seq: 2 }], deps());
        expect(ipc.steerCodexTurn).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
          runId: live.runId, turnId: live.data, prompt: "补充图片", imagePaths: ["photo.png"],
        }));
        expect(store().bySession[key].queue).toEqual([]);
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      });

      it.each(["up", "down"] as const)("moves a visible queued message %s across pending startup input", async direction => {
        const live = await start();
        store().queueMessage("queued first", [], undefined, tab);
        await submitDuringTurn("补充 1");
        await submitDuringTurn("补充 2");
        store().queueMessage("queued last", [], undefined, tab);
        const queue = store().bySession[key].queue;
        const item = direction === "up" ? queue[0] : queue.at(-1)!;
        store().moveQueued(item.id, direction, key);
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
        handleEngineEvents([live], deps());
        expect(store().bySession[key].queue.map(entry => entry.text)).toEqual(["queued last", "queued first"]);
        await vi.waitFor(() => expect(vi.mocked(ipc.steerCodexTurn).mock.calls.map(([request]) => request.prompt))
          .toEqual(["补充 1", "补充 2"]));
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      });

      it("preserves input typed while checking Persistent support until the start is confirmed", async () => {
        const validation = Promise.withResolvers<typeof catalog>();
        await store().setEffort("codex", "persistent");
        vi.mocked(ipc.steerCodexTurn).mockReset().mockResolvedValue("accepted");
        vi.mocked(ipc.listEngineModels).mockReturnValueOnce(validation.promise);
        const launching = store().send("first", []);
        await vi.waitFor(() => expect(store().bySession[key].streaming).toBe(true));
        await submitDuringTurn("尽快补充");
        validation.resolve(catalog);
        await launching;
        handleEngineEvents([ready], deps());
        expect(ipc.steerCodexTurn).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
          runId: ready.runId, turnId: ready.data, prompt: "尽快补充",
        }));
        expect(store().bySession[key].messages.map(item => item.text)).toEqual(["first", "尽快补充"]);
        expect(store().bySession[key].queue).toEqual([]);
      });

      it("retains startup input in the original session if a provider conflict prevents the turn", async () => {
        const channel = { providerId: "A", modelProvider: "relay" };
        useChatStore.setState({ providers: { codex: channel.providerId } });
        const live = await start();
        store().queueMessage("queued", [], undefined, tab);
        await submitDuringTurn("addition", ["extra.png"]);
        handleEngineEvents([{
          ...live, kind: "error",
          data: "CCGUI_CODEX_PROVIDER_CONFLICT:" + JSON.stringify({ ...channel, requiredProvider: "custom" }),
        }], deps());
        handleEngineEvents([{ ...live, seq: 2 }], deps());
        expect(store().bySession[key]).toMatchObject({
          streaming: false, codexProviderConflict: { channel },
          queue: [{ text: "queued" }, { text: "addition", images: ["extra.png"] }],
        });
        expect(store().drafts[key]).toBe("first");
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      });

      it("does not transfer a held message after the original permission was revoked", async () => {
        const live = await start();
        await submitDuringTurn("hold");
        store().setPermission("plan");
        store().setPermission("manual");
        handleEngineEvents([live], deps());
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
        expect(store().bySession[key].queue).toMatchObject([{ text: "hold", manualOnly: true }]);
      });

      it("leaves cancelled startup input out of the running turn", async () => {
        const live = await start();
        await submitDuringTurn("cancel me");
        const item = store().bySession[key].queue[0];
        store().removeQueued(item.id, key);
        handleEngineEvents([live], deps());
        expect(store().bySession[key].queue).toEqual([]);
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
      });

      it("retains the queue when Codex reports a lower effort", async () => {
        const live = await start();
        await submitDuringTurn("first addition");
        handleEngineEvents([
          { ...live, kind: "served", data: { model, effort: "high" } },
          { ...live, seq: 2 },
        ], deps());
        await submitDuringTurn("second addition");
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
        expect(store().bySession[key].queue.map(item => item.text)).toEqual(["first addition", "second addition"]);
      });

      it("keeps computer control scoped to a separate turn", async () => {
        handleEngineEvents([await start()], deps());
        await submitDuringTurn("/ccgui-cua inspect");
        expect(store().bySession[key].queue).toMatchObject([{ text: "inspect", computerUse: true }]);
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
      });

      it("keeps the usual queue when an ordinary turn is running", async () => {
        await store().send("ordinary", []);
        await submitDuringTurn("next");
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
        expect(store().bySession[key].queue.map(item => item.text)).toEqual(["next"]);
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      });

      it("keeps a compact command separate from live input", async () => {
        handleEngineEvents([await start()], deps());
        await submitDuringTurn("/compact");
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
        expect(store().bySession[key].queue.map(item => item.text)).toEqual(["/compact"]);
      });

      it("accepts text and images after the native turn is ready, keeping the same reply and clock", async () => {
        const live = await start();
        expect(steer("not ready")).toBe(false);
        handleEngineEvents([{ ...live, workspacePath: WS + "-other" }], deps());
        expect(steer("other workspace")).toBe(false);
        handleEngineEvents([live, { ...live, seq: 2, kind: "delta", data: "before" }], deps());
        const started = store().bySession[key].turnStartedAt;
        expect(steer("details", ["picture.png"])).toBe(true);
        expect(steer("", ["second.png"])).toBe(true);
        expect(steer("  ")).toBe(false);
        await vi.waitFor(() => expect(ipc.steerCodexTurn).toHaveBeenCalledTimes(2));
        expect(ipc.steerCodexTurn).toHaveBeenNthCalledWith(1, {
          runId: live.runId, sessionId: SID, turnId: "turn-1", permission: "manual",
          workspacePath: WS, prompt: "details", imagePaths: ["picture.png"],
        });
        const current = store().bySession[key];
        expect(current).toMatchObject({ streaming: true, turnStartedAt: started, queue: [] });
        expect(current.messages.map(row => row.text)).toEqual(["first", "before", "details", ""]);
        expect(turnStartIndex(current.messages)).toBe(1);
        await vi.waitFor(() => expect(store().bySession[key].pendingSteers).toEqual([]));
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
        expect(ipc.interruptSession).not.toHaveBeenCalled();
        handleEngineEvents([
          { ...live, seq: 3, kind: "delta", data: "after" },
          { ...live, seq: 4, kind: "done", data: { usage: null } },
          { ...live, seq: 5 },
        ], deps());
        expect(store().bySession[key].messages.map(row => row.text)).toEqual(["first", "before", "details", "", "after"]);
        expect(steer("finished")).toBe(false);
      });

      it("keeps commands and changed settings out of the running turn", async () => {
        const live = await start();
        handleEngineEvents([live], deps());
        expect(steer(" /compact")).toBe(false);
        expect(store().trySteer("wrong workspace", [], { ...tab, workspacePath: "other" })).toBe(false);
        expect(store().trySteer("new model", [], { ...tab, model: "another" })).toBe(false);
        localStorage.setItem(permissionKey, "plan");
        expect(steer("changed elsewhere")).toBe(false);
        localStorage.setItem(permissionKey, "manual");
        store().setPermission("plan");
        expect(steer("next plan")).toBe(false);
        store().setPermission("manual");
        await store().setEffort("codex", "medium");
        expect(steer("next effort")).toBe(false);
        await store().setEffort("codex", "persistent");
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
      });

      it("delivers new input immediately while retaining the existing queue", async () => {
        handleEngineEvents([await start()], deps());
        store().queueMessage("earlier", [], undefined, tab);
        await submitDuringTurn("later");
        expect(ipc.steerCodexTurn).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ prompt: "later" }));
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
        expect(store().bySession[key].queue.map(item => item.text)).toEqual(["earlier"]);
      });

      it.each(["event", "ack"] as const)("follows the draft's first session id by %s", async order => {
        const draft = { ...tab, sessionId: null, effort: "persistent" as const };
        const draftKey = sessionKey("codex", null, WS);
        useChatStore.setState({
          openTabs: [draft], active: draft, sessions: [],
          bySession: { [draftKey]: { ...EMPTY_SESSION } },
        });
        const launch = Promise.withResolvers<{ runId: string; sessionId: string }>();
        vi.mocked(ipc.steerCodexTurn).mockReset().mockResolvedValue("accepted");
        vi.mocked(ipc.sendMessage).mockReset().mockReturnValueOnce(launch.promise);
        const sending = store().send("first", []);
        await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
        const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
        expect(steer("no id")).toBe(false);
        if (order === "event") {
          handleEngineEvents([{ ...event, sessionId: null, seq: 1, kind: "session", data: SID, runId }], deps());
          handleEngineEvents([{ ...ready, runId, seq: 2 }], deps());
        }
        launch.resolve({ runId, sessionId: SID });
        await sending;
        if (order === "ack") handleEngineEvents([{ ...ready, runId, seq: 2 }], deps());
        expect(store().active).toMatchObject({ sessionId: SID, permission: "manual" });
        expect(steer("after adoption")).toBe(true);
        expect(ipc.steerCodexTurn).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
          sessionId: SID, runId, turnId: "turn-1", permission: "manual",
        }));
        expect(store().bySession[draftKey]).toBeUndefined();
        expect(store().bySession[key].messages.map(row => row.text)).toEqual(["first", "after adoption"]);
      });

      it("does not reopen a stopped turn when both acknowledgements arrive late", async () => {
        const live = await start();
        handleEngineEvents([live], deps());
        const response = Promise.withResolvers<"accepted">();
        vi.mocked(ipc.steerCodexTurn).mockReturnValueOnce(response.promise);
        expect(steer("last")).toBe(true);
        vi.mocked(ipc.interruptSession).mockResolvedValueOnce(true);
        await store().interrupt(tab);
        response.resolve("accepted");
        await response.promise;
        handleEngineEvents([{ ...live, seq: 3 }], deps());
        expect(steer("late")).toBe(false);
        expect(store().bySession[key]).toMatchObject({ streaming: false, queue: [] });
        expect(ipc.steerCodexTurn).toHaveBeenCalledTimes(1);
      });

      it.each(["accepted", "rejected", "unavailable"] as const)(
        "continues the ordinary queue after a late %s response without resending the addition",
        async result => {
          const live = await start();
          handleEngineEvents([live], deps());
          store().queueMessage("queued", [], undefined, tab);
          const response = Promise.withResolvers<typeof result>();
          vi.mocked(ipc.steerCodexTurn).mockReturnValueOnce(response.promise);
          expect(steer("addition", ["extra.png"])).toBe(true);
          handleEngineEvents([{ ...live, seq: 2, kind: "done", data: { usage: null } }], deps());
          expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
          response.resolve(result);
          await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
          expect(vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.prompt)).toEqual(["first", "queued"]);
          expect(ipc.steerCodexTurn).toHaveBeenCalledTimes(1);
          expect(store().bySession[key].queue).toEqual([]);
          if (result === "accepted") {
            expect(store().drafts[key]).toBeFalsy();
          } else {
            expect(store().drafts[key]).toBe("addition");
            expect(store().composerAttachments[key]?.images).toEqual(["extra.png"]);
          }
        },
      );

      it("keeps the replacement run and its draft intact on a late rejection", async () => {
        const live = await start();
        handleEngineEvents([live], deps());
        const response = Promise.withResolvers<"rejected">();
        vi.mocked(ipc.steerCodexTurn).mockReturnValueOnce(response.promise);
        expect(steer("unsent")).toBe(true);
        handleEngineEvents([{ ...live, kind: "done", seq: 3, data: { usage: null } }], deps());
        await store().send("replacement", []);
        store().setDraft(key, "later");
        response.resolve("rejected");
        await vi.waitFor(() => expect(store().bySession[key].queue).toHaveLength(1));
        const current = store().bySession[key];
        expect(current).toMatchObject({ streaming: true, error: null, queue: [{ text: "unsent", manualOnly: true }] });
        expect(current.messages.map(row => row.text)).toEqual(["first", "replacement"]);
        expect(store().drafts[key]).toBe("later");
        expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
      });

      it("never injects an unconfirmed message into a deleted session", async () => {
        handleEngineEvents([await start()], deps());
        const response = Promise.withResolvers<"unavailable">();
        vi.mocked(ipc.steerCodexTurn).mockReturnValueOnce(response.promise);
        expect(steer("removed")).toBe(true);
        await store().deleteSession("codex", SID);
        response.resolve("unavailable");
        await response.promise;
        expect(store().bySession[key]).toBeUndefined();
        expect(store().drafts[key]).toBeUndefined();
      });

      it("keeps a rejected input with its workspace when the same session is open elsewhere", async () => {
        handleEngineEvents([await start()], deps());
        const response = Promise.withResolvers<"rejected">();
        vi.mocked(ipc.steerCodexTurn).mockReturnValueOnce(response.promise);
        expect(steer("private", ["private.png"])).toBe(true);
        const elsewhere = { ...tab, workspacePath: WS + "-other" };
        useChatStore.setState({ active: elsewhere, openTabs: [tab, elsewhere] });
        response.resolve("rejected");
        await response.promise;
        expect(store().drafts[key]).toBeFalsy();
        expect(store().composerAttachments[key]?.images).toBeUndefined();
        expect(store().bySession[key].queue).toMatchObject([{
          text: "private", images: ["private.png"], source: { workspacePath: WS }, manualOnly: true,
        }]);
      });

      it("recovers the original input after history replaced the optimistic row", async () => {
        const live = await start();
        handleEngineEvents([live], deps());
        const response = Promise.withResolvers<"rejected">();
        vi.mocked(ipc.steerCodexTurn).mockReturnValueOnce(response.promise);
        expect(steer("restore", ["saved.png"])).toBe(true);
        handleEngineEvents([{ ...live, seq: 2, kind: "done", data: { usage: null } }], deps());
        useChatStore.setState(state => ({
          bySession: { [key]: { ...state.bySession[key], messages: state.bySession[key].messages.slice(0, 1) } },
        }));
        response.resolve("rejected");
        await response.promise;
        expect(store().drafts[key]).toBe("restore");
        expect(store().composerAttachments[key]?.images).toEqual(["saved.png"]);
      });

      it("continues the same markdown segment if input is rejected during streaming", async () => {
        const live = await start();
        handleEngineEvents([live, { ...live, seq: 2, kind: "delta", data: "**before" }], deps());
        const response = Promise.withResolvers<"rejected">();
        vi.mocked(ipc.steerCodexTurn).mockReturnValueOnce(response.promise);
        expect(steer("rejected")).toBe(true);
        handleEngineEvents([{ ...live, seq: 3, kind: "delta", data: " middle" }], deps());
        flushPendingStreams(useChatStore.setState);
        response.resolve("rejected");
        await response.promise;
        handleEngineEvents([
          { ...live, seq: 4, kind: "delta", data: " after**" },
          { ...live, seq: 5, kind: "done", data: { usage: null } },
        ], deps());
        expect(store().bySession[key].messages.map(row => row.text)).toEqual(["first", "**before middle after**"]);
      });

      it("ignores a ready event on an ordinary turn", async () => {
        await store().send("ordinary", []);
        await store().setEffort("codex", "persistent");
        handleEngineEvents([ready], deps());
        expect(steer("next")).toBe(false);
        expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
      });

      it.each(["unavailable", "rejected"] as const)("restores an unsent %s message with its images", async result => {
        handleEngineEvents([await start()], deps());
        vi.mocked(ipc.steerCodexTurn).mockResolvedValueOnce(result);
        expect(steer("more", ["photo.png"])).toBe(true);
        await vi.waitFor(() => expect(store().drafts[key]).toBe("more"));
        expect(store().composerAttachments[key]?.images).toEqual(["photo.png"]);
        expect(store().bySession[key].messages.map(row => row.text)).toEqual(["first"]);
        expect(store().bySession[key].streaming).toBe(true);
        expect(store().bySession[key].queue).toEqual([]);
        expect(ipc.interruptSession).not.toHaveBeenCalled();
      });

      it("keeps newer input when a rejection arrives after switching tabs", async () => {
        handleEngineEvents([await start()], deps());
        const response = Promise.withResolvers<"rejected">();
        vi.mocked(ipc.steerCodexTurn).mockReturnValueOnce(response.promise);
        expect(steer("unsent", ["image.png"])).toBe(true);
        store().setDraft(key, "new text");
        store().startNewChat("other", "codex");
        response.resolve("rejected");
        await vi.waitFor(() => expect(store().bySession[key].queue).toHaveLength(1));
        expect(store().bySession[key].queue[0]).toMatchObject({
          text: "unsent", images: ["image.png"], manualOnly: true,
          source: { engine: "codex", workspacePath: WS, permission: "manual" },
        });
        expect(store().drafts[key]).toBe("new text");
        expect(store().active?.workspacePath).toBe("other");
      });

      it("does not send an uncertain input twice, even if the turn finishes", async () => {
        const live = await start();
        handleEngineEvents([live], deps());
        vi.mocked(ipc.steerCodexTurn).mockRejectedValueOnce(new Error("disconnected"));
        expect(steer("extra")).toBe(true);
        await vi.waitFor(() => expect(store().bySession[key].error).toBeTruthy());
        handleEngineEvents([{ ...live, seq: 2, kind: "done", data: { usage: null } }], deps());
        expect(store().bySession[key].error).toBeTruthy();
        expect(store().bySession[key].deliveryUncertain).toBe(true);
        expect(store().bySession[key].messages.map(row => row.text)).toEqual(["first", "extra"]);
        expect(store().bySession[key].queue).toEqual([]);
        expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
        expect(ipc.steerCodexTurn).toHaveBeenCalledTimes(1);
      });
    });

    function finishFirst() {
      const event = { engine: "codex", sessionId: SID, runId: "first-run" };
      handleEngineEvents([
        { ...event, seq: 1, kind: "delta", data: "reply" },
        { ...event, seq: 2, kind: "done", data: { usage: null } },
      ], deps());
    }

    it("ignores a list read started while the next effort is still being saved", async () => {
      await store().send("first", []);
      await store().setEffort("codex", "persistent");
      vi.mocked(ipc.isSessionEffortPending).mockReturnValueOnce(true);
      vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta(model, "high"), engine: "codex" }]);
      await store().refreshSessions();
      expect(store().bySession[key].nextEffort).toBe("persistent");
      finishFirst();
      await store().send("second", []);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ effort: "persistent" }));
    });

    it.each(["done", "send now", "resend"])("keeps the submitting workspace and permission on %s", async path => {
      const other = { ...tab, workspacePath: "D:/other", permission: "bypass" as const };
      useChatStore.setState({ openTabs: [other, tab] });
      await store().send("first", []);
      if (path === "done") store().queueMessage("second", []);
      store().focusTab("codex", SID, other.workspacePath);
      finishFirst();
      if (path === "send now") {
        store().queueMessage("second", [], undefined, tab);
        await store().sendQueuedNow(store().bySession[key].queue[0].id, key);
      }
      if (path === "resend") await store().resendLastUser(key);

      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
      const target = { sessionId: SID, workspacePath: WS, permission: "manual" };
      expect(ipc.sendMessage).toHaveBeenNthCalledWith(1, expect.objectContaining({ ...target, prompt: "first" }));
      expect(ipc.sendMessage).toHaveBeenNthCalledWith(2, expect.objectContaining({
        ...target, prompt: path === "resend" ? "first" : "second",
      }));
    });

    it.each(["notified", "delayed", "removed"])("cancels a pending full-access launch after revocation in another window (%s)", async change => {
      store().setPermission("bypass");
      await store().setEffort("codex", "persistent");
      const pending = Promise.withResolvers<typeof catalog>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("first", ["a.png"]);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith("codex", WS, true));
      if (change === "removed") localStorage.removeItem(permissionKey);
      else localStorage.setItem(permissionKey, "manual");
      if (change === "notified") window.dispatchEvent(new StorageEvent("storage", {
        key: permissionKey, oldValue: "bypass", newValue: "manual",
      }));
      pending.resolve(catalog);
      await sending;
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(store().drafts[key]).toBe("first");
      expect(store().composerAttachments[key]?.images).toEqual(["a.png"]);
      expect(store().bySession[key].streaming).toBe(false);
      expect(store().streamingByKey[key]).toBeUndefined();
    });

    it("withdraws an unsent full-access message if another window revokes access during preparation", async () => {
      const { registerTurnHooks } = await import("@/features/plugins/runtime/hooks");
      const pending = Promise.withResolvers<void>();
      const prepare = vi.fn(() => pending.promise);
      const dispose = registerTurnHooks("test.permission-change", { beforeTurn: prepare });
      store().setPermission("bypass");
      const sending = store().send("pending message", ["a.png"]);
      try {
        await vi.waitFor(() => expect(prepare).toHaveBeenCalledTimes(1));
        localStorage.setItem(permissionKey, "manual");
        window.dispatchEvent(new StorageEvent("storage", {
          key: permissionKey, oldValue: "bypass", newValue: "manual",
        }));
        pending.resolve();
        await sending;
        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(store().drafts[key]).toBe("pending message");
        expect(store().composerAttachments[key]?.images).toEqual(["a.png"]);
        expect(store().bySession[key]).toMatchObject({ streaming: false, messages: [] });
        expect(hasUnackedSend(key)).toBe(false);
      } finally {
        pending.resolve();
        dispose();
      }
    });

    it.each(["auto", "bypass"])("keeps a visible read-only selection until the %s notification arrives", async saved => {
      localStorage.setItem(permissionKey, saved);
      await store().send("first", []);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ permission: "manual" }));
      store().queueMessage("second", ["image.png"]);
      const [queued] = store().bySession[key].queue;
      expect(queued.source?.permission).toBe("manual");
      window.dispatchEvent(new StorageEvent("storage", { key: permissionKey, oldValue: "manual", newValue: saved }));
      finishFirst();
      expect(store().bySession[key].queue).toMatchObject([{ id: queued.id, manualOnly: true }]);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    });

    it.each([["auto", "bypass"], ["plan", "bypass"], ["plan", "auto"]] as const)(
      "keeps the visible %s selection until the %s notification arrives", async (mode, saved) => {
        store().setPermission(mode);
        localStorage.setItem(permissionKey, saved);
        await store().send("first", []);
        expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ permission: mode }));
      });

    it("sends with manual permission before the other window's storage event arrives", async () => {
      store().setPermission("bypass");
      localStorage.setItem(permissionKey, "manual");
      expect(store().active?.permission).toBe("bypass");

      await store().send("first", []);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        engine: "codex", sessionId: SID, workspacePath: WS, prompt: "first", permission: "manual",
      }));
    });

    it.each([
      { timing: "before the manual storage event arrives", reverted: false },
      { timing: "when manual and bypass events arrive after both writes", reverted: true },
    ])("pauses a message queued with bypass $timing", async ({ reverted }) => {
      store().setPermission("bypass");
      await store().send("first", []);
      store().queueMessage("second", ["two.png"]);
      const [queued] = store().bySession[key].queue;
      expect(queued.source?.permission).toBe("bypass");
      expect(queued.manualOnly).toBeFalsy();

      localStorage.setItem(permissionKey, "manual");
      if (reverted) {
        localStorage.setItem(permissionKey, "bypass");
        window.dispatchEvent(new StorageEvent("storage", {
          key: permissionKey, oldValue: "bypass", newValue: "manual",
        }));
        window.dispatchEvent(new StorageEvent("storage", {
          key: permissionKey, oldValue: "manual", newValue: "bypass",
        }));
      }
      expect(store().active?.permission).toBe("bypass");
      finishFirst();
      expect(store().bySession[key].streaming).toBe(false);
      expect(store().bySession[key].queue).toMatchObject([{
        id: queued.id, text: "second", images: ["two.png"], manualOnly: true, source: { permission: "bypass" },
      }]);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        prompt: "first", permission: "bypass",
      }));
    });

    it.each(["reopen", "bypass"])("pauses a read-only queue when the tab changes to %s", async change => {
      await store().send("first", []);
      store().queueMessage("second", ["two.png"]);
      if (change === "reopen") {
        store().closeTab("codex", SID, WS);
        store().focusTab("codex", SID, WS);
      } else {
        store().setPermission("bypass");
      }
      expect.soft(tabPermission("codex", store().active, store().permission)).toBe(change === "reopen" ? "manual" : "bypass");
      finishFirst();
      expect(store().bySession[key].streaming).toBe(false);
      expect(store().bySession[key].queue).toMatchObject([{
        text: "second", images: ["two.png"], manualOnly: true,
        source: { engine: "codex", workspacePath: WS, permission: "manual" },
      }]);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        prompt: "first", workspacePath: WS, permission: "manual",
      }));
    });

    it.each(["close", "close and reopen", "switch to read-only", "switch back"])(
      "pauses the queued Persistent turn on %s while loading the model catalog",
      async change => {
        store().setPermission("bypass");
        await store().send("first", []);
        await store().setEffort("codex", "persistent");
        store().queueMessage("second", ["two.png"]);
        store().queueMessage("third", ["three.png"]);
        const second = {
          text: "second", images: ["two.png"],
          source: { engine: "codex", workspacePath: WS, permission: "bypass" },
        };
        expect(store().bySession[key].queue[0]).toMatchObject(second);
        const pending = Promise.withResolvers<typeof catalog>();
        vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
        vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "second-run", sessionId: SID });
        finishFirst();
        await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledExactlyOnceWith("codex", WS, true));
        if (change === "switch to read-only" || change === "switch back") {
          store().setPermission("manual");
          if (change === "switch back") store().setPermission("bypass");
        } else {
          store().closeTab("codex", SID, WS);
          if (change === "close and reopen") await store().selectSession("codex", SID, WS);
        }
        pending.resolve(catalog);
        await vi.waitFor(() => expect(hasUnackedSend(key)).toBe(false));
        expect.soft(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
          prompt: "first", workspacePath: WS, permission: "bypass",
        }));
        expect.soft(store().bySession[key].streaming).toBe(false);
        expect(store().bySession[key].queue).toMatchObject([
          { ...second, manualOnly: true },
          { text: "third", images: ["three.png"] },
        ]);
        const paused = store().bySession[key].queue[0];
        if (change === "close") await store().selectSession("codex", SID, WS);
        if (change === "switch to read-only") {
          await store().sendQueuedNow(paused.id, key);
          expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
          store().setPermission("bypass");
        }
        await store().sendQueuedNow(paused.id, key);
        await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
        expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
          prompt: "second", workspacePath: WS, permission: "bypass", imagePaths: ["two.png"],
        }));
        expect(store().bySession[key].queue.map(item => item.text)).toEqual(["third"]);
      },
    );

    it.each([false, true])("keeps stopped computer use at the queue head for manual recovery, waiting=%s", async waiting => {
      await store().setEffort("codex", "persistent");
      const pending = Promise.withResolvers<typeof catalog>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("A", ["a.png"], { computerUse: true });
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith("codex", WS, true));
      if (waiting) store().queueMessage("B", ["b.png"]);
      store().setDraft(key, "C");
      store().setComposerAttachments(key, { images: ["c.png"], previews: {}, error: null });
      await store().interrupt();
      const expected = [{ text: "A", images: ["a.png"] }];
      if (waiting) expected.push({ text: "B", images: ["b.png"] });
      expect(store().bySession[key].queue).toMatchObject(expected);
      const stopped = store().bySession[key].queue[0];
      expect(stopped.manualOnly).toBe(true);
      expect(store().drafts[key]).toBe("C");
      expect(store().composerAttachments[key].images).toEqual(["c.png"]);
      pending.resolve(catalog);
      await sending;
      expect(ipc.sendMessage).not.toHaveBeenCalled();

      await store().setEffort("codex", "high");
      store().setDraft(key, "");
      store().setComposerAttachments(key, null);
      await store().send("C", ["c.png"]);
      finishFirst();
      expect(store().bySession[key].streaming).toBe(false);
      expect(store().bySession[key].queue).toMatchObject(expected);
      expect(store().bySession[key].queue[0]).toMatchObject({ id: stopped.id, manualOnly: true });
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        prompt: "C", imagePaths: ["c.png"], computerUse: false, effort: "high",
      }));
    });

    function expectValidationFailure(error: string) {
      expect(ipc.listEngineModels).toHaveBeenCalledExactlyOnceWith("codex", WS, true);
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(store().bySession[key]).toMatchObject({
        error, streaming: false, compaction: null, messages: [], queue: [],
      });
      expect(store().streamingByKey[key]).toBeFalsy();
      expect(hasUnackedSend(key)).toBe(false);
      expect([...runRouting.values()]).not.toContain(key);
    }

    it("reports a missing submitted provider instead of sending through the newly selected one", async () => {
      await store().setProvider("codex", "A");
      await store().setEffort("codex", "persistent");
      const pending = Promise.withResolvers<typeof catalog>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("keep", ["a.png"]);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalled());
      await store().setProvider("codex", "B");
      const currentConfig = await ipc.getCliConfig();
      delete currentConfig.codex.providers.A;
      vi.mocked(ipc.getCliConfig).mockResolvedValueOnce(currentConfig);
      pending.resolve(catalog);
      await sending;

      expectValidationFailure(i18n.t("chat.queueProviderMissing"));
      expect(store().bySession[key].activeProvider).toBe("B");
      expect(store().drafts[key]).toBe("keep");
      expect(store().composerAttachments[key].images).toEqual(["a.png"]);
    });

    it.each(["manual", "threshold"] as const)("clears a failed %s compaction and permits a retry", async trigger => {
      await store().setEffort("codex", "persistent");
      store().setDraft(key, "unfinished");
      vi.mocked(ipc.listEngineModels).mockRejectedValueOnce(new Error("catalog offline"));
      const failed = store().compactContext(key, { trigger });
      expect(store().bySession[key].compaction).toMatchObject({ trigger, automatic: false });
      const error = i18n.t("chat.effortCatalogFailed", { reason: "catalog offline" });
      await expect(failed).rejects.toThrow(error);
      expectValidationFailure(error);
      expect(store().drafts[key]).toBe("unfinished");

      const retry = store().compactContext(key, { trigger });
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        sessionId: SID, prompt: "/compact", nativeCompact: true, effort: "persistent",
      })));
      expect(ipc.listEngineModels).toHaveBeenNthCalledWith(2, "codex", WS, true);
      expect(store().bySession[key].error).toBeNull();
      finishFirst();
      await retry;
      expect(store().bySession[key]).toMatchObject({ streaming: false, compaction: null, error: null });
      expect(store().streamingByKey[key]).toBeFalsy();
    });

    it("handles a rejected /compact command in the composer and retries it as native compaction", async () => {
      await store().setEffort("codex", "persistent");
      vi.mocked(ipc.listEngineModels).mockResolvedValueOnce({
        ...catalog, supportedReasoningEfforts: { [model]: ["high"] },
      });
      let submit!: ReturnType<typeof useComposerActions>["submit"];
      function Composer() {
        submit = useComposerActions({
          active: tab, sessionKey: key, streaming: false, images: [],
          clearImages: vi.fn(), importImageFiles: vi.fn(), supportsImages: true,
          composerInputRef: { current: null },
        }).submit;
        return null;
      }

      vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
      const root = createRoot(document.createElement("div"));
      try {
        await act(async () => root.render(createElement(Composer)));
        store().setDraft(key, "/compact");
        await act(async () => submit("/compact"));
        expectValidationFailure(i18n.t("chat.effortPersistentUnavailable"));
        expect(store().drafts[key]).toBeFalsy();

        await act(async () => submit("/compact"));
        await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
          sessionId: SID, prompt: "/compact", nativeCompact: true, effort: "persistent",
        })));
        expect(store().bySession[key].error).toBeNull();
        finishFirst();
        await vi.waitFor(() => expect(ipc.loadSessionPage).toHaveBeenCalledWith("codex", SID, 100));
        expect(store().bySession[key]).toMatchObject({ streaming: false, compaction: null, error: null });
      } finally {
        await act(async () => root.unmount());
        vi.unstubAllGlobals();
      }
    });

    it("uses the submitted provider, model and permission until the next turn", async () => {
      await store().setProvider("codex", "A");
      await store().setEffort("codex", "persistent");
      const pending = Promise.withResolvers<typeof catalog>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("first", []);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith("codex", WS, true));
      await store().setProvider("codex", "B");
      await store().setModel("codex", "next-model");
      store().setPermission("plan");
      pending.resolve(catalog);
      await sending;
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        prompt: "first", providerId: "A", model, permission: "manual", workspacePath: WS,
      }));
      finishFirst();
      await store().setEffort("codex", "high");
      await store().send("second", []);
      expect(ipc.sendMessage).toHaveBeenNthCalledWith(2, expect.objectContaining({
        prompt: "second", providerId: "B", model: "next-model", permission: "plan", workspacePath: WS,
      }));
      expect(ipc.rememberSessionProvider).toHaveBeenLastCalledWith("codex", SID, "B");
    });

    it("allows immediate reload and retry after stopping local validation", async () => {
      await store().setEffort("codex", "persistent");
      const pending = Promise.withResolvers<typeof catalog>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("first", []);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith("codex", WS, true));
      await store().interrupt();
      expect(ipc.interruptSession).not.toHaveBeenCalled();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(hasUnackedSend(key)).toBe(false);
      const accepted = vi.fn();
      await store().reloadSession(store().sessions[0], { onAccepted: accepted });
      expect(accepted).toHaveBeenCalledOnce();
      expect(ipc.loadSessionPage).toHaveBeenCalled();

      await store().setEffort("codex", "persistent");
      store().setDraft(key, "");
      await store().send("retry", []);
      pending.reject(new Error("late response"));
      await sending;
      expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ prompt: "retry" }));
      expect(store().bySession[key]).toMatchObject({ streaming: true, error: null, queue: [] });
      expect(store().drafts[key]).toBeFalsy();
      await store().interrupt();
      expect(ipc.interruptSession).toHaveBeenCalledExactlyOnceWith("first-run");
    });

    it.each(["refresh", "plugin"])("applies the latest effort from %s when done drains the queue", async source => {
      await store().send("first", []);
      store().queueMessage("second", []);
      if (source === "refresh") {
        vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta(model, "low"), engine: "codex" }]);
        await store().refreshSessions();
      } else {
        await store().setEffort("codex", "persistent");
        setPluginSessionEffort("codex", SID, WS, "low");
      }
      expect(store().bySession[key].activeEffort).toBe("high");
      finishFirst();
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
      expect(ipc.sendMessage).toHaveBeenNthCalledWith(1, expect.objectContaining({ effort: "high" }));
      expect(ipc.sendMessage).toHaveBeenNthCalledWith(2, expect.objectContaining({ prompt: "second", effort: "low" }));
      expect(ipc.rememberSessionEffort).toHaveBeenLastCalledWith("codex", SID, "low");
      expect(ipc.listEngineModels).not.toHaveBeenCalled();
    });

    it.each([
      ["deleteSession", "success"], ["deleteSession", "failure"],
      ["removeWorkspace", "success"], ["removeWorkspace", "failure"],
    ])("discards a pending Persistent send after %s on catalog %s", async (remove, outcome) => {
      const workspace = { id: "demo", path: WS, name: "demo", lastOpenedAt: null, sortOrder: null, groupId: null };
      useChatStore.setState({ workspaces: [workspace] });
      await store().setEffort("codex", "persistent");
      const pending = Promise.withResolvers<typeof catalog>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("first", ["a.png"]);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledExactlyOnceWith("codex", WS, true));
      expect(hasUnackedSend(key)).toBe(true);

      if (remove === "deleteSession") {
        await store().deleteSession("codex", SID);
        expect(ipc.deleteSession).toHaveBeenCalledExactlyOnceWith("codex", SID);
      } else {
        vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([]);
        await store().removeWorkspace(workspace.id);
        expect(ipc.removeWorkspace).toHaveBeenCalledExactlyOnceWith(workspace.id);
      }
      expect(store().actionError).toBeNull();
      expect(store().bySession[key]).toBeUndefined();
      if (outcome === "success") pending.resolve(catalog);
      else pending.reject(new Error("catalog offline"));
      await sending;

      expect.soft(ipc.sendMessage).not.toHaveBeenCalled();
      expect.soft(hasUnackedSend(key)).toBe(false);
      expect.soft(store().openTabs).toHaveLength(0);
      expect.soft(store().bySession[key]).toBeUndefined();
      expect.soft(store().streamingByKey[key]).toBeFalsy();
      expect.soft(store().drafts[key]).toBeUndefined();
      expect.soft(store().composerAttachments[key]).toBeUndefined();
    });

    it("keeps a stopped Persistent message manual after Send Now fails and sends the new prompt", async () => {
      await store().setEffort("codex", "persistent");
      const pending = Promise.withResolvers<typeof catalog>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("first", ["a.png"]);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith("codex", WS, true));
      store().setDraft(key, "second");
      await store().interrupt();
      pending.resolve(catalog);
      await sending;
      expect(store().bySession[key].queue).toMatchObject([{ text: "first", images: ["a.png"], manualOnly: true }]);
      const stopped = store().bySession[key].queue[0];

      vi.mocked(ipc.listEngineModels).mockRejectedValueOnce(new Error("catalog offline"));
      await store().sendQueuedNow(stopped.id, key);
      await vi.waitFor(() => expect(store().bySession[key].error).toContain("catalog offline"));
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect.soft(store().bySession[key].queue).toMatchObject([{ id: stopped.id, manualOnly: true }]);
      expect(store().drafts[key]).toBe("second");
      store().setDraft(key, "");
      await store().send("second", ["b.png"]);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      expect.soft(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        prompt: "second", imagePaths: ["b.png"], effort: "persistent",
      }));
      finishFirst();
      expect(store().bySession[key].queue).toMatchObject([{
        id: stopped.id, text: "first", images: ["a.png"], manualOnly: true,
      }]);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    });

    it("requires Send Now after changing a queued message's permission and switching back", async () => {
      await store().send("first", []);
      store().queueMessage("second", ["two.png"]);
      const { id } = store().bySession[key].queue[0];
      store().setPermission("plan");
      store().setPermission("manual");
      finishFirst();
      expect(store().bySession[key].queue).toMatchObject([{ id, text: "second", manualOnly: true }]);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      await store().sendQueuedNow(id, key);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenNthCalledWith(2, expect.objectContaining({
        prompt: "second", imagePaths: ["two.png"], permission: "manual",
      })));
      expect(store().bySession[key].queue).toEqual([]);
    });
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

    it("keeps the next draft separate when the session event precedes the first acknowledgement", async () => {
      const launch = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
      store().setPermission("manual");
      const sending = store().send("first", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
      handleEngineEvents([{ runId, engine: "codex", sessionId: null, seq: 1, kind: "session", data: SID }], deps());
      expect(store().active?.sessionId).toBe(SID);
      store().startNewChat(WS, "codex");
      store().setPermission("bypass");
      store().setDraft(key, "next draft");
      launch.resolve({ runId, sessionId: SID });
      await sending;
      expect(store().active).toMatchObject({ sessionId: null, permission: "bypass" });
      expect(store().drafts[key]).toBe("next draft");
      expect(store().drafts[nativeKey]).toBeUndefined();
      expect(store().openTabs.find(tab => tab.sessionId === SID)?.permission).toBe("manual");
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

    it.each(["before session adoption", "after session adoption", "after stop confirmation"])(
      "stops a first turn that acquires its session id during interrupt when done arrives %s",
      async timing => {
        const runId = "stopping-first-run";
        vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: null });
        await store().send("first", []);
        expect(runRouting.get(runId)).toBe(key);
        expect(store().bySession[key].streaming).toBe(true);

        const confirmation = Promise.withResolvers<boolean>();
        vi.mocked(ipc.interruptSession).mockReturnValueOnce(confirmation.promise);
        const stopping = store().interrupt();
        await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledExactlyOnceWith(runId));
        const done = () => handleEngineEvents([
          { runId, engine: "codex", sessionId: SID, seq: 2, kind: "done", data: { usage: null } },
        ], deps());
        if (timing === "before session adoption") done();
        handleEngineEvents([{ runId, engine: "codex", sessionId: null, seq: 1, kind: "session", data: SID }], deps());
        if (timing === "after session adoption") done();
        confirmation.resolve(true);
        await stopping;

        function expectStopped() {
          expect(store().active?.sessionId).toBe(SID);
          expect(store().bySession[nativeKey].streaming).toBe(false);
          expect(store().bySession[key]?.streaming).toBeFalsy();
          expect(store().streamingByKey).toEqual({});
          expect(runRouting.size).toBe(0);
        }
        expectStopped();
        if (timing === "after stop confirmation") {
          done();
          expectStopped();
        }
      },
    );

    it.each([
      ["focusTab", "manual"], ["focusTab", "plan"],
      ["startNewChat", "manual"], ["startNewChat", "plan"],
    ] as const)("restores a closed draft via %s with %s after Persistent validation fails", async (reopen, permission) => {
      store().setPermission(permission);
      const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngineModels>>>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("keep", ["a.png"]);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledExactlyOnceWith("codex", WS, true));
      store().closeTab("codex", null, WS);
      expect(store().openTabs).toHaveLength(0);
      pending.reject(new Error("catalog offline"));
      await sending;
      expect(ipc.sendMessage).not.toHaveBeenCalled();

      if (reopen === "focusTab") store().focusTab("codex", null, WS);
      else store().startNewChat(WS, "codex");
      expect(store().active).toMatchObject({
        engine: "codex", sessionId: null, workspacePath: WS, permission, effort: "persistent",
      });
      expect(store().drafts[key]).toBe("keep");
      expect(store().composerAttachments[key].images).toEqual(["a.png"]);
      expect(store().bySession[key].streaming).toBe(false);
    });

    it("restores a closed draft selection when validation returns the first prompt to its queue", async () => {
      store().setPermission("manual");
      const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngineModels>>>();
      vi.mocked(ipc.listEngineModels).mockReturnValueOnce(pending.promise);
      const sending = store().send("first", ["a.png"]);
      await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalled());
      store().queueMessage("second", []);
      store().closeTab("codex", null, WS);
      pending.reject(new Error("offline"));
      await sending;
      store().startNewChat(WS, "codex");
      expect(store().active).toMatchObject({ permission: "manual", effort: "persistent", model });
      expect(store().bySession[key].queue).toMatchObject([
        { text: "first", images: ["a.png"], manualOnly: true },
        { text: "second", manualOnly: true },
      ]);
      expect(ipc.sendMessage).not.toHaveBeenCalled();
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
      expect(store().bySession[key].queue[0].manualOnly).toBe(true);
      store().queueMessage("C", []);
      await store().sendQueuedNow(store().bySession[key].queue[0].id, key);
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

    it("uses medium when /new from Claude reuses an empty draft with a model that lacks Persistent", async () => {
      expect(store().active).toMatchObject({ engine: "codex", sessionId: null, effort: "persistent" });
      await store().selectSession("claude", SID, WS);
      await store().setModel("codex", "standard", undefined, false);
      store().setActiveEngine("codex");
      store().startNewChat(WS);

      expect(store().openTabs).toHaveLength(2);
      expect(store().active).toMatchObject({
        engine: "codex", sessionId: null, workspacePath: WS, model: "standard", effort: "medium",
      });
      await store().send("new", []);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        engine: "codex", sessionId: null, model: "standard", effort: "medium", prompt: "new",
      }));
    });

    it.each(["empty", "text", "image", "running"])("applies a cross-engine /new selection to an eligible draft (%s)", async state => {
      const source = { engine: "claude", sessionId: SID, workspacePath: WS };
      const draft = { engine: "codex", sessionId: null, workspacePath: WS };
      const occupied = { ...draft, model, permission: "manual" as const, effort: "persistent" as const };
      const existing = state === "empty" ? draft : occupied;
      useChatStore.setState({
        active: existing, openTabs: [existing, source], models: { codex: "default" },
      });
      if (state === "text") store().setDraft(key, "unfinished");
      if (state === "image") store().setComposerAttachments(key, { images: ["a.png"], previews: {}, error: null });
      if (state === "running") await store().send("in progress", []);

      store().focusTab("claude", SID, WS);
      await store().setModel("codex", "chosen");
      store().setActiveEngine("codex");
      store().startNewChat(WS);
      expect(store().models.codex).toBe("default");
      expect(store().openTabs).toHaveLength(2);
      if (state === "empty") {
        await store().send("new", []);
        expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
          engine: "codex", model: "chosen", workspacePath: WS, prompt: "new",
        }));
      } else {
        expect(store().active).toMatchObject(occupied);
        if (state === "text") expect(store().drafts[key]).toBe("unfinished");
        if (state === "image") expect(store().composerAttachments[key].images).toEqual(["a.png"]);
        if (state === "running") {
          expect(store().bySession[key].streaming).toBe(true);
          expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
            prompt: "in progress", model, effort: "persistent", permission: "manual",
          }));
        }
      }
    });

    it.each(["constructor", "toString", "__proto__", "unlisted", "inherited", "invalid"])(
      "requires an own array of efforts before sending with custom model %s", async id => {
        await store().setModel("codex", id);
        await store().setEffort("codex", "persistent");
        vi.mocked(ipc.listEngineModels).mockResolvedValueOnce({
          models: [{ id: model, provider: "codex" }], authoritative: true,
          supportedReasoningEfforts: Object.assign(Object.create({ inherited: ["persistent"] }), {
            [model]: ["persistent"], invalid: "persistent",
          }),
        });
        await store().send("keep", ["a.png"]);
        expect(ipc.listEngineModels).toHaveBeenCalledExactlyOnceWith("codex", WS, true);
        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(store().bySession[key].error).toBeTruthy();
        expect(store().bySession[key].streaming).toBe(false);
        expect(store().drafts[key]).toBe("keep");
        expect(store().composerAttachments[key].images).toEqual(["a.png"]);
      },
    );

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
    expect(ipc.listEngineModels).toHaveBeenCalledExactlyOnceWith("codex", WS, true);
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

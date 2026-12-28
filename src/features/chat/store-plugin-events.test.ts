import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { pluginBus, SESSION_ACTIVATED_TOPIC, SESSION_SELECTION_CHANGED_TOPIC } from "@/features/plugins/runtime/events";
import { setPluginSessionEffort, useChatStore } from "./store";
import { OPEN_TABS_KEY } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";
import { handleEngineEvents } from "./store/engine-events";

describe("setPluginSessionEffort (ctx.sessions.setEffort backend)", () => {
  beforeEach(resetStore);

  it("patches an existing session, persists it, and clears the tab stamp", () => {
    const tab = {
      engine: "codex",
      sessionId: "s-effort",
      workspacePath: WS,
      effort: "low" as const,
    };
    const key = "codex/s-effort";
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION } },
    });
    vi.mocked(ipc.rememberSessionEffort).mockClear();

    setPluginSessionEffort("codex", "s-effort", WS, "high");

    expect(useChatStore.getState().bySession[key].activeEffort).toBe("high");
    expect(ipc.rememberSessionEffort).toHaveBeenCalledWith("codex", "s-effort", "high");
    // Stamps cleared so refreshSessions cannot resurrect the old level.
    expect(useChatStore.getState().openTabs[0].effort).toBeUndefined();
    expect(useChatStore.getState().active?.effort).toBeUndefined();
    const persisted = JSON.parse(localStorage.getItem(OPEN_TABS_KEY) ?? "[]");
    expect(persisted[0].effort).toBeUndefined();
  });

  it("rejects unknown sessions instead of minting a ghost entry", () => {
    vi.mocked(ipc.rememberSessionEffort).mockClear();
    expect(() => setPluginSessionEffort("codex", "nope", WS, "high")).toThrow(
      "unknown session",
    );
    expect(useChatStore.getState().bySession["codex/nope"]).toBeUndefined();
    expect(ipc.rememberSessionEffort).not.toHaveBeenCalled();
  });

  it("rejects an empty effort and missing ids", () => {
    const key = "codex/s-effort";
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION } } });
    expect(() => setPluginSessionEffort("codex", "s-effort", WS, "  ")).toThrow(
      "non-empty",
    );
    expect(() => setPluginSessionEffort("", "s-effort", WS, "high")).toThrow(
      "required",
    );
  });
});
describe("session://activated emissions", () => {
  beforeEach(resetStore);

  function watch() {
    const seen: unknown[] = [];
    const dispose = pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) => seen.push(data));
    return { seen, dispose };
  }

  /** What a plugin that finishes loading right now would replay. */
  function retained() {
    const replay: unknown[] = [];
    pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) => replay.push(data))();
    return replay;
  }

  it("startNewChat announces the switch, but not a re-focus of the same pending tab", () => {
    const { seen, dispose } = watch();
    try {
      const existing = { engine: "claude", sessionId: "s-1", workspacePath: WS };
      useChatStore.setState({
        activeEngine: "claude",
        active: existing,
        openTabs: [existing],
      });

      useChatStore.getState().startNewChat(WS);
      expect(seen.at(-1)).toEqual({
        engine: "claude",
        sessionId: null,
        provider: null,
        model: null,
      });

      // Re-focusing the existing pending tab is not a switch: no event.
      const count = seen.length;
      useChatStore.getState().startNewChat(WS);
      expect(seen.length).toBe(count);
    } finally {
      dispose();
    }
  });

  it("keeps the retained activation current when the send response brings the native id", async () => {
    const { seen, dispose } = watch();
    try {
      useChatStore.setState({ activeEngine: "omp", sessions: [] });
      useChatStore.getState().startNewChat(WS);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({
        runId: "run-adopt",
        sessionId: "s-9",
      });

      await useChatStore.getState().send("hi", []);
      expect(useChatStore.getState().active?.sessionId).toBe("s-9");
      // The adoption re-emits the activation with the native id...
      expect(seen.at(-1)).toEqual({
        engine: "omp",
        sessionId: "s-9",
        provider: null,
        model: "kimi-k3",
      });

      // ...so a later model change can repair the retained snapshot.
      await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
      expect(retained()).toEqual([
        {
          engine: "omp",
          sessionId: "s-9",
          provider: null,
          model: "fufei/kimi-k3",
        },
      ]);
    } finally {
      dispose();
    }
  });

  it("keeps the retained activation current when a session event names the native id", async () => {
    const { seen, dispose } = watch();
    try {
      useChatStore.setState({ activeEngine: "omp", sessions: [] });
      useChatStore.getState().startNewChat(WS);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({
        runId: "run-named",
        sessionId: null,
      });
      await useChatStore.getState().send("hi", []);

      handleEngineEvents(
        [
          {
            runId: "run-named",
            sessionId: null,
            engine: "omp",
            seq: 1,
            kind: "session",
            data: "s-9",
          },
        ],
        engineDeps(),
      );

      expect(useChatStore.getState().active?.sessionId).toBe("s-9");
      expect(seen.at(-1)).toEqual({
        engine: "omp",
        sessionId: "s-9",
        provider: null,
        model: "kimi-k3",
      });

      await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
      expect(retained()).toEqual([
        {
          engine: "omp",
          sessionId: "s-9",
          provider: null,
          model: "fufei/kimi-k3",
        },
      ]);
    } finally {
      dispose();
    }
  });

  it("publishes the hydrated default model on the startup activation", async () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    localStorage.setItem(OPEN_TABS_KEY, JSON.stringify([tab]));
    localStorage.setItem("ccgui-next.activeSession:v1", JSON.stringify(tab));
    vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([
      {
        id: "w-1",
        path: WS,
        name: "ws",
        lastOpenedAt: null,
        sortOrder: null,
        groupId: null,
      },
    ]);
    vi.mocked(ipc.getAppSettings).mockResolvedValueOnce({
      defaultModels: { claude: "claude-default-x" },
    } as never);

    await useChatStore.getState().init();

    // The activation was emitted AFTER settings hydration, so a plugin
    // loading late replays the default model instead of null.
    expect(retained()).toEqual([
      {
        engine: "claude",
        sessionId: null,
        provider: null,
        model: "claude-default-x",
      },
    ]);
  });
});

describe("session://selection-changed emissions", () => {
  beforeEach(resetStore);

  function watch(topic: string) {
    const seen: unknown[] = [];
    const dispose = pluginBus.on(topic, (data) => seen.push(data));
    return { seen, dispose };
  }

  function retained() {
    const replay: unknown[] = [];
    pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) => replay.push(data))();
    return replay;
  }

  it("announces the adoption once when the session event beats the send response", async () => {
    useChatStore.setState({ activeEngine: "omp", sessions: [] });
    useChatStore.getState().startNewChat(WS);
    const activated = watch(SESSION_ACTIVATED_TOPIC);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        handleEngineEvents(
          [
            {
              runId: "run-race",
              sessionId: null,
              engine: "omp",
              seq: 1,
              kind: "session",
              data: "s-7",
            },
          ],
          engineDeps(),
        );
        return { runId: "run-race", sessionId: "s-7" };
      });

      await useChatStore.getState().send("hi", []);

      expect(useChatStore.getState().active?.sessionId).toBe("s-7");
      expect(
        activated.seen.filter(
          (p) => (p as { sessionId: unknown }).sessionId === "s-7",
        ),
      ).toEqual([
        { engine: "omp", sessionId: "s-7", provider: null, model: "kimi-k3" },
      ]);
      // Adopting the native id is an activation, not a selection change.
      expect(changed.seen).toEqual([]);
    } finally {
      activated.dispose();
      changed.dispose();
    }
  });

  it("does not read the adoption's half-applied tab strip as a model change", async () => {
    useChatStore.setState({ activeEngine: "omp", sessions: [] });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({
      runId: "run-reported",
      sessionId: null,
    });
    await useChatStore.getState().send("hi", []);
    const activated = watch(SESSION_ACTIVATED_TOPIC);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      // The engine names the concrete model before the session id: the
      // tab's pick still wins on the composer, so nothing changed for plugins.
      handleEngineEvents(
        [
          { runId: "run-reported", sessionId: null, engine: "omp", seq: 1, kind: "model", data: "glm-5" },
          { runId: "run-reported", sessionId: null, engine: "omp", seq: 2, kind: "session", data: "s-9" },
        ],
        engineDeps(),
      );

      expect(useChatStore.getState().active?.sessionId).toBe("s-9");
      expect(changed.seen).toEqual([]);
      expect(activated.seen.at(-1)).toEqual({
        engine: "omp",
        sessionId: "s-9",
        provider: null,
        model: "fufei/kimi-k3",
      });
    } finally {
      activated.dispose();
      changed.dispose();
    }
  });

  it("follows a default-channel edit made outside the picker (Settings)", async () => {
    useChatStore.setState({ activeEngine: "omp", providers: { omp: "chan-a" } });
    useChatStore.getState().startNewChat(WS);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      vi.mocked(ipc.getCliConfig).mockResolvedValueOnce({
        omp: { current: "chan-b", providers: [] },
      } as never);

      await useChatStore.getState().refreshEngines();

      expect(changed.seen).toEqual([
        { engine: "omp", sessionId: null, provider: "chan-b", model: "kimi-k3" },
      ]);
      expect(retained()).toEqual([
        { engine: "omp", sessionId: null, provider: "chan-b", model: "kimi-k3" },
      ]);
    } finally {
      changed.dispose();
    }
  });

  it("publishes the model the loaded history reveals", async () => {
    useChatStore.setState({
      activeEngine: "omp",
      sessions: [
        {
          engine: "omp",
          sessionId: "s-old",
          workspacePath: WS,
          title: "old",
          updatedAt: 0,
        } as SessionMeta,
      ],
    });
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [
        { role: "user", text: "q", ts: "2026-01-01T00:00:00Z" },
        {
          role: "assistant",
          text: "a",
          ts: "2026-01-01T00:00:01Z",
          model: "glm-5",
        },
      ],
      nextBefore: null,
      subagentHistory: [],
    } as never);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      await useChatStore.getState().selectSession("omp", "s-old", WS);

      expect(changed.seen).toEqual([
        { engine: "omp", sessionId: "s-old", provider: null, model: "glm-5" },
      ]);
      expect(retained()).toEqual([
        { engine: "omp", sessionId: "s-old", provider: null, model: "glm-5" },
      ]);
    } finally {
      changed.dispose();
    }
  });

  it("emits a picker change exactly once", async () => {
    const tab = { engine: "omp", sessionId: "s-1", workspacePath: WS };
    useChatStore.setState({ activeEngine: "omp", active: tab, openTabs: [tab] });
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      await useChatStore.getState().setModel("omp", "fufei/kimi-k3");

      expect(changed.seen).toEqual([
        {
          engine: "omp",
          sessionId: "s-1",
          provider: null,
          model: "fufei/kimi-k3",
        },
      ]);
    } finally {
      changed.dispose();
    }
  });

  it("leaves tab switches to session://activated", async () => {
    const a = { engine: "omp", sessionId: "s-1", workspacePath: WS, model: "m-a" };
    const b = { engine: "omp", sessionId: "s-2", workspacePath: WS, model: "m-b" };
    useChatStore.setState({ activeEngine: "omp", active: a, openTabs: [a, b] });
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      useChatStore.getState().focusTab("omp", "s-2", WS);
      useChatStore.getState().startNewChat(WS);

      expect(changed.seen).toEqual([]);
    } finally {
      changed.dispose();
    }
  });
});

/** 会话分叉的点击入口（真机反馈：点分支后当前窗口变空白）。
 *
 *  分叉是**点击即落盘**的（后端在 `fork_session` 里就写好继承过来的前缀转录本
 *  并登记 `sessions` 行），所以分支页签从出现的第一刻起就有历史可读。这里盯的
 *  是**页签**：如果 `openTabs` 里没有它，页签条上就看不到这条分支，用户无法切回
 *  原会话，观感就是"当前窗口被清空了"。 */

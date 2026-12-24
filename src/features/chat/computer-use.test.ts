import { beforeEach, describe, expect, it, vi } from "vitest";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { ipc, type EngineInfo, type SessionMeta } from "@/lib/ipc";

/**
 * 电脑操控 (computer use) send path: the `/ccgui-cua <task>` flag has to
 * reach `sendMessage` (that is what mounts the driver backend-side), and an
 * engine that cannot mount it must be refused up front — never sent as an
 * ordinary chat the user did not ask for.
 */

// jsdom has no __TAURI_INTERNALS__, so the app would see itself as a
// web-access client; these are desktop sends (web: computer-use-web.test.ts).
vi.mock("@/lib/platform", async (original) => ({
  ...(await original<typeof import("@/lib/platform")>()),
  isWeb: false,
}));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    interruptSession: vi.fn(async () => true),
    liveRuns: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
    computerUseSetActive: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    listSessions: vi.fn(async () => []),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    grantScope: vi.fn(async () => "/data"),
    grantRoot: vi.fn(async () => {}),
    refreshSessionUsage: vi.fn(async () => null),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const WS = "/tmp/ws";
const { useChatStore } = await import("./store");
const { runRouting, settledRuns, untrackRun } = await import("./store/stream");
const { sessionKey } = await import("./store/persistence");
const { engineSupportsComputerUse } = await import("./computer-use");

const KEY = sessionKey("omp", "s-1", WS);

function engine(id: string, supportsComputerUse: boolean): EngineInfo {
  return {
    id,
    available: true,
    enabled: true,
    supportsImages: true,
    supportsComputerUse,
    permissions: ["auto"],
  };
}

describe("engineSupportsComputerUse", () => {
  it("reads the engine's own capability flag", () => {
    const engines = [engine("omp", true), engine("codex", false)];
    expect(engineSupportsComputerUse(engines, "omp")).toBe(true);
    expect(engineSupportsComputerUse(engines, "codex")).toBe(false);
  });

  it("treats an engine missing from the catalog as unsupported", () => {
    expect(engineSupportsComputerUse([], "omp")).toBe(false);
  });
});

describe("computer-use sends", () => {
  beforeEach(() => {
    vi.mocked(ipc.interruptSession).mockClear();
    for (const id of runRouting.keys()) untrackRun(id);
    runRouting.clear();
    settledRuns.clear();
    vi.mocked(ipc.sendMessage).mockClear();
    vi.mocked(ipc.computerUseSetActive).mockClear();
    useChatStore.setState({
      engines: [engine("omp", true)],
      active: { engine: "omp", sessionId: "s-1", workspacePath: WS },
      openTabs: [{ engine: "omp", sessionId: "s-1", workspacePath: WS }],
      activeEngine: "omp",
      models: {},
      efforts: {},
      bySession: {},
      streamingByKey: {},
      unseen: {},
      drafts: {},
    });
  });

  it("carries the flag to sendMessage and arms Esc-to-stop", async () => {
    await useChatStore.getState().send("打开计算器", [], { computerUse: true });
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({
        engine: "omp",
        prompt: "打开计算器",
        computerUse: true,
      }),
    );
    expect(vi.mocked(ipc.computerUseSetActive)).toHaveBeenCalledWith(true);
  });

  it("sends an ordinary turn with the flag off", async () => {
    await useChatStore.getState().send("你好", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ computerUse: false }),
    );
    expect(vi.mocked(ipc.computerUseSetActive)).not.toHaveBeenCalled();
  });

  it.each([false, true])("resends using only the last message's computer-use choice (remote: %s)", async remote => {
    const { handleEngineEvents } = await import("./store/engine-events");
    const session = { engine: "claude", sessionId: `grant-${remote}`, workspacePath: WS };
    const key = sessionKey(session.engine, session.sessionId, WS);
    useChatStore.setState({ engines: [engine("claude", true)], active: session, openTabs: [session], activeEngine: "claude" });
    const deps = { get: useChatStore.getState, set: useChatStore.setState, drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn() };
    const runId = `local-${remote}`;
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: session.sessionId });
    await useChatStore.getState().send("Desktop", [], { computerUse: true });
    handleEngineEvents([{ ...session, runId, kind: "done", seq: 1, data: { usage: null } }], deps);
    if (remote) {
      const request = { ...session, runId: "phone-grant", remoteRequestId: "phone-grant" };
      handleEngineEvents([
        { ...request, kind: "session", seq: 1, data: session.sessionId, remotePrompt: { text: "Phone", ts: Date.now() } },
        { ...request, kind: "permission_denied", seq: 2, data: { tool: "Read", path: "/data/file" } },
        { ...request, kind: "done", seq: 3, data: { usage: null } },
      ], deps);
      const grant = useChatStore.getState().bySession[key].messages.find(row => row.grant)!;
      await useChatStore.getState().respondToGrant(key, grant.seq, true);
      expect(ipc.grantRoot).toHaveBeenCalled();
    }
    await useChatStore.getState().resendLastUser(key);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: remote ? "Phone" : "Desktop", computerUse: !remote }));
  });

  it("refuses an engine that cannot mount the driver", async () => {
    useChatStore.setState({ engines: [engine("codex", false)] });
    await useChatStore
      .getState()
      .send("打开计算器", [], { computerUse: true });
    // No turn: the user asked for machine control, and a text-only run would
    // silently pretend it happened.
    expect(vi.mocked(ipc.sendMessage)).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[KEY]?.error).toBeTruthy();
  });

  it("keeps the flag on a queued computer-use turn", async () => {
    useChatStore.getState().queueMessage("打开计算器", [], {
      computerUse: true,
    });
    const queued = useChatStore.getState().bySession[KEY]?.queue ?? [];
    expect(queued).toHaveLength(1);
    expect(queued[0].computerUse).toBe(true);

    // Drain it the way the queue does on user request. sendQueuedNow hands the
    // row to drainQueue, which fires sendPrompt without awaiting it, and
    // sendPrompt collects plugin turn contributions before the send — the
    // invoke lands a few microtasks later.
    await useChatStore.getState().sendQueuedNow(queued[0].id);
    await vi.waitFor(() =>
      expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
        expect.objectContaining({ prompt: "打开计算器", computerUse: true }),
      ),
    );
  });

  it("retries a targeted emergency stop if the host has not registered the run yet", async () => {
    const launch = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false);
    const sending = useChatStore.getState().send("test", [], { computerUse: true });
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
    const [provisionalId] = runRouting.keys();
    try {
      await useChatStore.getState().interrupt(null, provisionalId);
    } finally {
      launch.resolve({ runId: "native-id", sessionId: null });
      await sending;
    }
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([[provisionalId], ["native-id"]]);
    expect(useChatStore.getState().bySession[KEY].streaming).toBe(false);
    expect(runRouting.size).toBe(0);
    expect(vi.mocked(ipc.computerUseSetActive).mock.calls).toEqual([[true], [false]]);
  });

  it("Stop owns cancellation when the host check finishes before the interrupt", async () => {
    const { handleEngineEvents } = await import("./store/engine-events");
    const target: SessionMeta = {
      engine: "omp", sessionId: "s-1", workspacePath: WS, filePath: "/tmp/s-1.jsonl",
      title: "A", preview: "", fileSize: 1, fileMtimeMs: 1, messageCount: 1,
      createdAt: 1, updatedAt: 1, pinned: false, customTitle: null,
    };
    const live = Promise.withResolvers<string[]>();
    const stop = Promise.withResolvers<boolean>();
    const finished: string[] = [];
    const dispose = registerTurnHooks("test.stop-refresh", {
      afterTurn: turn => { finished.push(turn.status); },
    });
    try {
      await useChatStore.getState().send("test", [], { computerUse: true });
      vi.mocked(ipc.liveRuns).mockReturnValueOnce(live.promise);
      vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
      vi.mocked(ipc.loadSessionPage).mockClear();
      const onAccepted = vi.fn();
      const reload = useChatStore.getState().reloadSession(target, { onAccepted });
      const interrupt = useChatStore.getState().interrupt();
      live.resolve([]);
      await reload;
      expect(onAccepted).not.toHaveBeenCalled();
      expect(ipc.loadSessionPage).not.toHaveBeenCalled();
      stop.resolve(true);
      await interrupt;
      handleEngineEvents([{ runId: "run-1", sessionId: "s-1", engine: "omp", seq: 2, kind: "done", data: {} }], {
        set: useChatStore.setState, get: useChatStore.getState, drainQueue: vi.fn(),
        markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
      });
      await Promise.resolve();
      expect(finished).toEqual(["cancelled"]);
      expect(vi.mocked(ipc.computerUseSetActive).mock.calls).toEqual([[true], [false]]);
    } finally {
      live.resolve([]);
      stop.resolve(true);
      dispose();
    }
  });

  it("disarms Esc-to-stop when the turn settles", async () => {
    await useChatStore.getState().send("打开计算器", [], { computerUse: true });
    vi.mocked(ipc.computerUseSetActive).mockClear();
    const { handleEngineEvents } = await import("./store/engine-events");
    handleEngineEvents(
      [
        {
          runId: "run-1",
          sessionId: "s-1",
          engine: "omp",
          seq: 2,
          kind: "done" as const,
          data: { usage: null },
        },
      ],
      {
        set: useChatStore.setState,
        get: useChatStore.getState,
        drainQueue: () => {},
        markUnseenIfBackground: () => {},
        upsertSessionMeta: () => {},
      },
    );
    expect(vi.mocked(ipc.computerUseSetActive)).toHaveBeenCalledWith(false);
  });
});

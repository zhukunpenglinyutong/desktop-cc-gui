import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { listenComputerUseEscape } from "@/lib/events";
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
    rememberSessionProvider: vi.fn(async () => {}),
    listWorkspaces: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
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
const { handleEngineEvents } = await import("./store/engine-events");
const { flushPendingStreams, routeRun, runRouting, settledRuns, untrackRun } = await import("./store/stream");
const { sessionKey } = await import("./store/persistence");
const { engineSupportsComputerUse } = await import("./computer-use");

const KEY = sessionKey("omp", "s-1", WS);
const OTHER = { engine: "omp", sessionId: "s-2", workspacePath: WS };
const OTHER_KEY = sessionKey(OTHER.engine, OTHER.sessionId, WS);

function engineDeps() {
  return {
    set: useChatStore.setState, get: useChatStore.getState, drainQueue: vi.fn(),
    markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
  };
}

function done(runId: string, sessionId = "s-1") {
  handleEngineEvents([{ runId, sessionId, engine: "omp", seq: 2, kind: "done", data: {} }], engineDeps());
}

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
  let escape: () => void;
  beforeAll(async () => {
    await useChatStore.getState().init();
    escape = vi.mocked(listenComputerUseEscape).mock.calls[0][0];
  });

  beforeEach(() => {
    vi.mocked(ipc.interruptSession).mockClear();
    for (const id of runRouting.keys()) untrackRun(id);
    runRouting.clear();
    settledRuns.clear();
    vi.mocked(ipc.sendMessage).mockClear();
    vi.mocked(ipc.computerUseSetActive).mockClear();
    vi.mocked(ipc.rememberSessionModel).mockClear();
    vi.mocked(ipc.rememberSessionEffort).mockClear();
    vi.mocked(ipc.rememberSessionProvider).mockClear();
    useChatStore.setState({
      engines: [engine("omp", true)],
      active: { engine: "omp", sessionId: "s-1", workspacePath: WS },
      openTabs: [{ engine: "omp", sessionId: "s-1", workspacePath: WS }, OTHER],
      activeEngine: "omp",
      models: {},
      efforts: {},
      providers: {},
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

    expect(await useChatStore.getState().sendQueuedNow(queued[0].id)).toBe(true);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "打开计算器", computerUse: true }),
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
      escape();
      expect(ipc.interruptSession).toHaveBeenCalledWith(provisionalId);
      expect(runRouting.has(provisionalId)).toBe(false);
    } finally {
      launch.resolve({ runId: "native-id", sessionId: null });
      await sending;
    }
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([[provisionalId], ["native-id"]]);
    expect(useChatStore.getState().bySession[KEY].streaming).toBe(false);
    expect(runRouting.size).toBe(0);
    expect(vi.mocked(ipc.computerUseSetActive).mock.calls).toEqual([[true], [false]]);
  });

  it("targets the acknowledged owner on Esc, even after switching tabs", async () => {
    await useChatStore.getState().send("test", [], { computerUse: true });
    const provisional = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    expect(runRouting.has(provisional)).toBe(false);
    expect(runRouting.get("run-1")).toBe(KEY);
    expect(useChatStore.getState().bySession[KEY].computerUseRunId).toBe("run-1");
    useChatStore.setState({ active: OTHER });

    escape();
    await vi.waitFor(() => expect(runRouting.has("run-1")).toBe(false));
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([["run-1"]]);
    expect(useChatStore.getState().bySession[KEY].interrupted).toBe(true);
    expect(vi.mocked(ipc.computerUseSetActive).mock.calls).toEqual([[true], [false]]);
  });

  it.each(["requested", "acknowledged"])("follows a session event under the %s id before ACK", async identity => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS };
    const id = `native-${identity}`;
    const nativeKey = sessionKey("omp", id, WS);
    const real = `owner-${identity}`;
    useChatStore.setState({
      active: tab, openTabs: [tab],
      models: { omp: "test-model" }, efforts: { omp: "high" }, providers: { omp: "test-provider" },
    });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      handleEngineEvents([{
        runId: identity === "requested" ? runId! : real, engine: "omp", sessionId: null,
        kind: "session", data: id, seq: 1,
      }], engineDeps());
      return { runId: real, sessionId: null };
    });
    expect(await useChatStore.getState().send("test", [], { computerUse: true })).toBe(true);
    expect(runRouting).toEqual(new Map([[real, nativeKey]]));
    expect(useChatStore.getState().bySession[nativeKey].computerUseRunId).toBe(real);
    expect(ipc.rememberSessionModel).toHaveBeenCalledExactlyOnceWith("omp", id, "test-model");
    expect(ipc.rememberSessionEffort).toHaveBeenCalledExactlyOnceWith("omp", id, "high");
    expect(ipc.rememberSessionProvider).toHaveBeenCalledExactlyOnceWith("omp", id, "test-provider");
    escape();
    await vi.waitFor(() => expect(runRouting.size).toBe(0));
    expect(ipc.interruptSession).toHaveBeenCalledExactlyOnceWith(real);
  });

  it("moves text still pending at a same-id native session acknowledgement", async () => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS };
    useChatStore.setState({ active: tab, openTabs: [tab] });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      handleEngineEvents([{
        runId: runId!, engine: "omp", sessionId: null, seq: 1, kind: "delta", data: "early",
      }], engineDeps());
      return { runId: runId!, sessionId: "native-ack" };
    });
    await useChatStore.getState().send("test", [], { computerUse: true });
    const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    done(runId, "native-ack");
    flushPendingStreams(useChatStore.setState);
    const { bySession } = useChatStore.getState();
    expect(bySession["omp/native-ack"].messages.at(-1)).toMatchObject({ text: "early", live: false });
    expect(bySession[sessionKey("omp", null, WS)]).toBeUndefined();
  });

  it("does not replay a buffered legacy launch after Esc cancelled its provisional owner", async () => {
    const runId = "cancelled-legacy";
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{
        runId, sessionId: "s-1", engine: "omp", seq: 1, kind: "delta", data: "buffered",
      }], engineDeps());
      escape();
      return { runId, sessionId: "s-1" };
    });
    expect(await useChatStore.getState().send("stop", [], { computerUse: true })).toBe(false);
    flushPendingStreams(useChatStore.setState);
    const state = useChatStore.getState();
    expect(ipc.interruptSession).toHaveBeenCalledWith(runId);
    expect(state.bySession[KEY]).toMatchObject({ streaming: false, interrupted: true });
    expect(state.streamingByKey[KEY]).toBeUndefined();
    expect(state.bySession[KEY].messages.some(row => row.live)).toBe(false);
    expect(runRouting.size).toBe(0);
  });

  it("keeps Esc armed until the last local owner stops", async () => {
    vi.mocked(ipc.sendMessage)
      .mockResolvedValueOnce({ runId: "first-owner", sessionId: "s-1" })
      .mockResolvedValueOnce({ runId: "second-owner", sessionId: "s-2" });
    const chat = useChatStore.getState();
    await chat.send("first", [], { computerUse: true });
    await chat.send("second", [], { computerUse: true }, OTHER);
    done("first-owner");
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(false);
    expect(runRouting.get("second-owner")).toBe(OTHER_KEY);

    escape();
    await vi.waitFor(() => expect(ipc.computerUseSetActive).toHaveBeenCalledWith(false));
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([["second-owner"]]);
    expect(runRouting.size).toBe(0);
  });

  it("does not transfer an already confirmed owner to a conflicting ACK", async () => {
    vi.mocked(ipc.sendMessage)
      .mockResolvedValueOnce({ runId: "conflicting-owner", sessionId: null })
      .mockResolvedValueOnce({ runId: "conflicting-owner", sessionId: null });
    const chat = useChatStore.getState();
    await chat.send("first", [], { computerUse: true }, OTHER);
    expect(await chat.send("second", [], { computerUse: true })).toBe(false);
    expect(runRouting).toEqual(new Map([["conflicting-owner", OTHER_KEY]]));
    expect(useChatStore.getState().bySession[KEY].streaming).toBe(false);
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(false);

    escape();
    await vi.waitFor(() => expect(ipc.computerUseSetActive).toHaveBeenCalledWith(false));
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([["conflicting-owner"]]);
  });

  it.each(["session", "tombstone"])("does not rearm an id retained only by the %s", async retained => {
    const id = `terminal-before-ack-${retained}`;
    const launch = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = useChatStore.getState().send("test", [], { computerUse: true });
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
    try {
      routeRun(id, KEY);
      done(id);
      expect(settledRuns.get(id)?.kind).toBe("done");
      expect(useChatStore.getState().bySession[KEY].settledRunIds).toContain(id);
      settledRuns.delete(id);
      if (retained === "tombstone") {
        useChatStore.setState(s => ({
          bySession: { [KEY]: { ...s.bySession[KEY], settledRunIds: [] } },
        }));
      }
    } finally {
      launch.resolve({ runId: id, sessionId: "s-1" });
      await sending;
    }
    expect(runRouting.size).toBe(0);
    expect(useChatStore.getState().bySession[KEY].streaming).toBe(false);
    expect(vi.mocked(ipc.computerUseSetActive).mock.calls).toEqual([[true], [false]]);
    escape();
    expect(ipc.interruptSession).not.toHaveBeenCalled();
  });

  it("Stop owns cancellation when the host check finishes before the interrupt", async () => {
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
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "stop-refresh", sessionId: null });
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
      done("stop-refresh");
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
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "normal-done", sessionId: "s-1" });
    await useChatStore.getState().send("打开计算器", [], { computerUse: true });
    vi.mocked(ipc.computerUseSetActive).mockClear();
    done("normal-done");
    expect(vi.mocked(ipc.computerUseSetActive)).toHaveBeenCalledWith(false);
    expect(runRouting.size).toBe(0);
    expect(useChatStore.getState().bySession[KEY].streaming).toBe(false);
  });
});

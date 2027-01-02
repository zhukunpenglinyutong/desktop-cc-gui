import { beforeEach, describe, expect, it, vi } from "vitest";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { ipc } from "@/lib/ipc";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION, runRouting, settledRuns, untrackRun } from "./store/stream";

/** A send can wait in the backend while the CLI is still being located. Stop
 *  makes that call fail with CCGUI_SEND_CANCELLED: a stop, not an error. */

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(),
    interruptSession: vi.fn(async () => true),
    liveRuns: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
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
const KEY = sessionKey("claude", "s-1", WS);
const TAB = { engine: "claude", sessionId: "s-1", workspacePath: WS };
const QUEUED = { id: "q-1", text: "later", images: [], queuedAt: 0 };

const session = () => useChatStore.getState().bySession[KEY]!;

describe("a send stopped while its CLI is being located", () => {
  let launch: PromiseWithResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>;
  let finished: string[];

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    for (const id of [...runRouting.keys()]) untrackRun(id);
    runRouting.clear();
    settledRuns.clear();
    launch = Promise.withResolvers();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    useChatStore.setState({
      active: TAB,
      activeEngine: "claude",
      openTabs: [TAB],
      models: {},
      efforts: {},
      drafts: {},
      unseen: {},
      streamingByKey: {},
      bySession: { [KEY]: { ...EMPTY_SESSION, queue: [QUEUED] } },
    });
    finished = [];
    return registerTurnHooks("test.stopped-send", {
      afterTurn: (turn) => void finished.push(turn.status),
    });
  });

  async function start() {
    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
    expect(session().streaming).toBe(true);
    // Wrapped: an async function would wait for a returned promise.
    return { sending };
  }

  function expectStopped() {
    expect(session().error).toBeNull();
    expect(session().streaming).toBe(false);
    expect(session().queue).toEqual([QUEUED]);
    expect(runRouting.size).toBe(0);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(finished).toEqual(["cancelled"]);
  }

  it("ends quietly after one Stop, and the next message goes out normally", async () => {
    const { sending } = await start();
    const runId = vi.mocked(ipc.sendMessage).mock.calls[0]![0].runId;
    await useChatStore.getState().interrupt();
    expect(ipc.interruptSession).toHaveBeenCalledWith(runId);
    launch.reject("CCGUI_SEND_CANCELLED");
    await sending;
    expectStopped();

    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "next", sessionId: "s-1" });
    await useChatStore.getState().send("again", []);
    expect(session().streaming).toBe(true);
    expect(session().error).toBeNull();
  });

  it("ends the same way when another client stopped it", async () => {
    const { sending } = await start();
    launch.reject(new Error("CCGUI_SEND_CANCELLED"));
    await sending;
    expectStopped();
    expect(session().messages.some((message) => message.text === "hello")).toBe(false);
  });

  it("still reports a launch that really failed", async () => {
    useChatStore.setState({ bySession: { [KEY]: { ...EMPTY_SESSION } } });
    const { sending } = await start();
    launch.reject("failed to spawn claude");
    await sending;
    expect(session().error).toContain("failed to spawn claude");
    expect(finished).toEqual(["failed"]);
  });
});

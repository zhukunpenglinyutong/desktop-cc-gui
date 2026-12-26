import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "../store";
import { reapOrphanedRuns, settledRuns } from "./engine-events";
import { askLoops, openAskLoop } from "./ask-loop";
import { sessionKey } from "./persistence";
import { bufferStreamPart, drainPending, EMPTY_SESSION, routeRun as route, runRouting, staleRunKey, touchRun, untrackRun } from "./stream";

vi.mock("@/lib/platform", async (original) => ({
  ...(await original<typeof import("@/lib/platform")>()),
  isWeb: false,
}));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "acknowledged", sessionId: "s-silent" })),
    computerUseSetActive: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    liveRuns: vi.fn(),
    rescanSessions: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const SILENT = sessionKey("codex", "s-silent", "/tmp/ws");
const OTHER = sessionKey("claude", "s-other", "/tmp/ws");
const STARTED = Date.UTC(2026, 9, 29);
const PAST_TTL = STARTED + 31 * 60_000;
const liveRuns = vi.mocked(ipc.liveRuns);

const reap = (candidates: Array<[string, string]>) =>
  reapOrphanedRuns(useChatStore.setState, candidates);

const streaming = (key: string) => useChatStore.getState().bySession[key]?.streaming;

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(STARTED);
  liveRuns.mockReset();
});

afterEach(() => {
  drainPending(SILENT);
  askLoops.delete(SILENT);
  settledRuns.clear();
  for (const id of runRouting.keys()) untrackRun(id);
  runRouting.clear();
  vi.useRealTimers();
});

describe("computer-use acknowledgment", () => {
  it("tracks the acknowledged computer-use run until the host confirms it is gone", async () => {
    const tab = { engine: "codex", sessionId: "s-silent", workspacePath: "/tmp/ws" };
    useChatStore.setState({
      engines: [{ id: tab.engine, enabled: true, available: true, supportsComputerUse: true,
        supportsImages: true, permissions: ["auto"] }],
      active: tab, openTabs: [tab], models: {}, efforts: {}, providers: {},
      bySession: { [SILENT]: { ...EMPTY_SESSION } }, streamingByKey: {},
    });
    expect(await useChatStore.getState().send("test", [], { computerUse: true })).toBe(true);
    const provisional = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    expect(runRouting.has(provisional)).toBe(false);
    expect(staleRunKey("acknowledged")).toBeUndefined();
    vi.setSystemTime(PAST_TTL);
    expect(staleRunKey(provisional)).toBeUndefined();
    expect(staleRunKey("acknowledged")).toBe(SILENT);

    const answer = Promise.withResolvers<string[]>();
    liveRuns.mockReturnValueOnce(answer.promise);
    const checking = reap(route("next", OTHER));
    expect(liveRuns).toHaveBeenCalledWith(["acknowledged"]);
    expect(streaming(SILENT)).toBe(true);
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(false);
    answer.resolve([]);
    await checking;
    expect(runRouting.has("acknowledged")).toBe(false);
    expect(staleRunKey("acknowledged")).toBeUndefined();
    expect(settledRuns.get("acknowledged")?.kind).toBe("error");
    expect(streaming(SILENT)).toBe(false);
    expect(vi.mocked(ipc.computerUseSetActive).mock.calls).toEqual([[true], [false]]);
  });

});

describe("orphan sweep", () => {
  beforeEach(() => {
    useChatStore.setState({
      bySession: {
        [SILENT]: { ...EMPTY_SESSION, streaming: true },
        [OTHER]: { ...EMPTY_SESSION, streaming: true },
      },
      streamingByKey: { [SILENT]: true, [OTHER]: true },
      retryingByKey: {},
    });
    route("run-silent", SILENT);
    vi.setSystemTime(PAST_TTL);
  });

  it("keeps a run silent past 30 minutes routed while the host still runs it", async () => {
    // A long command or a question waiting on the user emits nothing; the
    // silence alone must not stop the spinner under a live turn.
    liveRuns.mockResolvedValue(["run-silent"]);

    await reap(route("run-next", OTHER));

    expect(liveRuns).toHaveBeenCalledWith(["run-silent"]);
    expect(runRouting.get("run-silent")).toBe(SILENT);
    expect(streaming(SILENT)).toBe(true);
    // Re-stamped as alive: the very next routing does not ask again.
    await reap(route("run-after", OTHER));
    expect(liveRuns).toHaveBeenCalledTimes(1);
  });

  it("drains pending text once and settles the last segment of a dead run", async () => {
    liveRuns.mockResolvedValue([]);
    useChatStore.setState({
      bySession: { [SILENT]: { ...EMPTY_SESSION, streaming: true,
        messages: [{ seq: 1, role: "assistant", text: "部分", live: true, ts: null }] } },
    });
    bufferStreamPart(SILENT, "delta", "回复🙂", null);
    await reap(route("run-next", OTHER));
    const session = useChatStore.getState().bySession[SILENT];
    expect(session.streaming).toBe(false);
    expect(session.messages).toMatchObject([{ text: "部分回复🙂", live: false }]);
    expect(drainPending(SILENT)).toBeNull();
    expect(settledRuns.get("run-silent")?.kind).toBe("error");
  });

  it("does not consume the replacement turn while waiting for the host", async () => {
    const answer = Promise.withResolvers<string[]>();
    liveRuns.mockReturnValueOnce(answer.promise);
    const reaping = reap(route("other-run", OTHER));
    route("replacement", SILENT);
    bufferStreamPart(SILENT, "delta", "new turn", null);
    answer.resolve([]);
    await reaping;
    expect(streaming(SILENT)).toBe(true);
    expect(drainPending(SILENT)?.parts).toEqual([{ kind: "delta", text: "new turn" }]);
  });

  it("retires only the swept run's cards and ask loop alongside a live replacement", async () => {
    const card = (seq: number, runId: string, permission = false) => ({
      seq, role: "question", text: "Pick", ts: null,
      question: {
        runId, requestId: String(seq), questions: [], status: "pending" as const,
        ...(permission && { permission: { toolName: "Read", input: {} } }),
      },
    });
    const valid = card(3, "replacement");
    openAskLoop(SILENT, { base: "Pick", seq: 1, requestId: "1", runId: "run-silent" });
    useChatStore.setState({ bySession: { [SILENT]: {
      ...EMPTY_SESSION, streaming: true, messages: [card(1, "run-silent"), card(2, "run-silent", true), valid],
    } } });
    liveRuns.mockResolvedValue([]);
    await reap(route("replacement", SILENT));
    const session = useChatStore.getState().bySession[SILENT];
    expect(session.streaming).toBe(true);
    expect(session.messages.map(m => m.question?.status)).toEqual(["cancelled", "cancelled", "pending"]);
    expect(session.messages[2]).toBe(valid);
    expect(askLoops.has(SILENT)).toBe(false);
  });

  it("settles a silent run the host no longer runs", async () => {
    liveRuns.mockResolvedValue([]);

    await reap(route("run-next", OTHER));

    expect(runRouting.has("run-silent")).toBe(false);
    expect(streaming(SILENT)).toBe(false);
    expect(useChatStore.getState().streamingByKey[SILENT]).toBeUndefined();
    expect(streaming(OTHER)).toBe(true);
  });

  it("keeps candidates routed when the host check fails, and asks again next sweep", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    liveRuns.mockRejectedValueOnce(new Error("bridge down")).mockResolvedValueOnce([]);

    await reap(route("run-next", OTHER));

    expect(warn).toHaveBeenCalledWith(expect.any(String), "bridge down");
    expect(runRouting.get("run-silent")).toBe(SILENT);
    expect(streaming(SILENT)).toBe(true);

    await reap(route("run-after", OTHER));

    expect(liveRuns).toHaveBeenCalledTimes(2);
    expect(streaming(SILENT)).toBe(false);
    warn.mockRestore();
  });

  it("does not settle a run that spoke while the host check was in flight", async () => {
    let answer!: (live: string[]) => void;
    liveRuns.mockReturnValue(new Promise((resolve) => (answer = resolve)));

    const reaping = reap(route("run-next", OTHER));
    touchRun("run-silent");
    answer([]);
    await reaping;

    expect(runRouting.get("run-silent")).toBe(SILENT);
    expect(streaming(SILENT)).toBe(true);
  });
});

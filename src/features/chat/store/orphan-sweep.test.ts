import "../chat-ipc-test-fixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "../store";
import { reapOrphanedRuns, settledRuns } from "./engine-events";
import { askLoops, openAskLoop } from "./ask-loop";
import { sessionKey } from "./persistence";
import { bufferStreamPart, drainPending, EMPTY_SESSION, routeRun, runRouting, touchRun, untrackRun } from "./stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    liveRuns: vi.fn(),
    rescanSessions: vi.fn(async () => {}),
  },
}));

const SILENT = sessionKey("codex", "s-silent", "/tmp/ws");
const OTHER = sessionKey("claude", "s-other", "/tmp/ws");
const STARTED = Date.UTC(2026, 9, 29);
const PAST_TTL = STARTED + 31 * 60_000;
const liveRuns = vi.mocked(ipc.liveRuns);
const routed: string[] = [];

/** Route a run and remember it, so afterEach can untrack it: the activity
 *  map is module state and would leak stale runs into the next test. */
function route(runId: string, key: string) {
  routed.push(runId);
  return routeRun(runId, key);
}

const reap = (candidates: Array<[string, string]>) =>
  reapOrphanedRuns(useChatStore.setState, candidates);

const streaming = (key: string) => useChatStore.getState().bySession[key]?.streaming;

describe("orphan sweep", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(STARTED);
    liveRuns.mockReset();
    runRouting.clear();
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

  afterEach(() => {
    drainPending(SILENT);
    askLoops.delete(SILENT);
    settledRuns.clear();
    for (const runId of routed.splice(0)) untrackRun(runId);
    vi.useRealTimers();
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

  it.each(["run-silent", "preparing-replacement"])("clears only the orphan's ownership (active %s)", async activeRunId => {
    liveRuns.mockResolvedValue([]);
    useChatStore.setState({
      bySession: { [SILENT]: { ...EMPTY_SESSION, streaming: true, activeRunId } },
    });
    await reap(route("run-other", OTHER));
    const session = useChatStore.getState().bySession[SILENT];
    const replacement = activeRunId !== "run-silent";
    expect(session.activeRunId).toBe(replacement ? activeRunId : undefined);
    expect(session.streaming).toBe(replacement);
    expect(Boolean(useChatStore.getState().streamingByKey[SILENT])).toBe(replacement);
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

  it("releases the detached orphan's transcript and indexes without touching its replacement", async () => {
    const pending = "new:codex:/tmp/ws";
    const key = "launch:run-silent:" + pending;
    runRouting.set("run-silent", key);
    const replacement = { ...EMPTY_SESSION, streaming: true, activeRunId: "new-run" };
    useChatStore.setState({
      bySession: {
        [key]: { ...EMPTY_SESSION, activeRunId: "run-silent", pendingRunId: "run-silent", streaming: true,
          messages: [{ role: "user", seq: 1, ts: null, text: "old" }] },
        [pending]: replacement,
      },
      streamingByKey: { [key]: true, [pending]: true },
      retryingByKey: { [key]: true }, unseen: { [key]: true },
    });
    liveRuns.mockResolvedValue([]);
    await reap(route("new-run", pending));
    const state = useChatStore.getState();
    expect(state.bySession[key]).toBeUndefined();
    expect(state.bySession[pending]).toBe(replacement);
    expect(state.streamingByKey).toEqual({ [pending]: true });
    expect(state.retryingByKey).toEqual({});
    expect(state.unseen).toEqual({});
    expect(runRouting.get("new-run")).toBe(pending);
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

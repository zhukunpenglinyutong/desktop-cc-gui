import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { listenEngineEvents } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import { sessionKey, useChatStore, type QueuedMessage } from "./store";
import { EMPTY_SESSION, runRouting } from "./store/stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    listWorkspaces: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    getAppSettings: vi.fn(async () => ({})),
    getCliConfig: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    sendMessage: vi.fn(async () => ({ runId: "queued-run", sessionId: null })),
  },
}));

vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const tab = { engine: "codex", sessionId: "first", workspacePath: "/tmp/ws" };
const other = { ...tab, sessionId: "second" };
const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
const otherKey = sessionKey(other.engine, other.sessionId, other.workspacePath);
let deliver: Parameters<typeof listenEngineEvents>[0];

function initialQueue(): QueuedMessage[] {
  return [
    { id: "q1", text: "检查代码", images: [], queuedAt: 1 },
    { id: "q2", text: "查看截图", images: ["a.png", "b.png"], computerUse: true, queuedAt: 2 },
    { id: "q3", text: "总结结果", images: [], queuedAt: 3 },
  ];
}

function queue(session = key) {
  return useChatStore.getState().bySession[session].queue;
}

describe("editing queued messages", () => {
  beforeAll(async () => {
    await useChatStore.getState().init();
    deliver = vi.mocked(listenEngineEvents).mock.calls[0][0];
  });

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    runRouting.clear();
    useChatStore.setState({
      active: tab,
      activeEngine: tab.engine,
      openTabs: [tab, other],
      streamingByKey: { [key]: true, [otherKey]: true },
      bySession: {
        [key]: { ...EMPTY_SESSION, streaming: true, turnStartedAt: Date.now(), queue: initialQueue() },
        [otherKey]: { ...EMPTY_SESSION, streaming: true, queue: initialQueue() },
      },
    });
  });

  it("updates the draft in place and saves only the text without changing send order", () => {
    const { editQueued, finishQueuedEdit } = useChatStore.getState();
    const [head, item, tail] = initialQueue();
    editQueued(item.id, item.text);
    expect(queue()[1].editText).toBe(item.text);

    editQueued(item.id, "对比两张截图");
    expect(queue()).toEqual([head, { ...item, editText: "对比两张截图" }, tail]);

    finishQueuedEdit(item.id, true);
    expect(queue()).toEqual([head, { ...item, text: "对比两张截图" }, tail]);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it("discards the draft on cancel", () => {
    const { editQueued, finishQueuedEdit } = useChatStore.getState();
    editQueued("q2", "临时修改");
    expect(queue()[1].editText).toBe("临时修改");

    finishQueuedEdit("q2", false);
    expect(queue()).toEqual(initialQueue());
  });

  it("keeps a whitespace-only draft open when there are no images", () => {
    const { editQueued, finishQueuedEdit } = useChatStore.getState();
    const blank = " \t\n ";
    editQueued("q1", blank);
    finishQueuedEdit("q1", true);

    expect(queue()[0]).toEqual({ ...initialQueue()[0], editText: blank });
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it("allows an image-only message after clearing the text", () => {
    const { editQueued, finishQueuedEdit } = useChatStore.getState();
    editQueued("q2", "");
    finishQueuedEdit("q2", true);

    expect(queue()[1]).toEqual({ ...initialQueue()[1], text: "" });
  });

  it("targets the original tab by key even when the new tab has the same queue ids", () => {
    const { editQueued, finishQueuedEdit } = useChatStore.getState();
    editQueued("q1", "第一页草稿");
    useChatStore.setState({ active: other });
    editQueued("q1", "第二页草稿");
    editQueued("q1", "第一页定稿", key);
    finishQueuedEdit("q1", true, key);

    expect(queue()[0]).toEqual({ ...initialQueue()[0], text: "第一页定稿" });
    expect(queue(otherKey)[0]).toEqual({ ...initialQueue()[0], editText: "第二页草稿" });
  });

  it("retains the edited message when the engine cannot run computer use", async () => {
    const { editQueued, finishQueuedEdit, removeQueued } = useChatStore.getState();
    const [, second, third] = initialQueue();
    removeQueued("q1", key);
    editQueued(second.id, "检查附件", key);
    runRouting.set("computer-use-queue", key);
    deliver([{
      runId: "computer-use-queue", engine: tab.engine, sessionId: tab.sessionId,
      seq: 1, kind: "done", data: { usage: null },
    }]);
    finishQueuedEdit(second.id, true, key);
    expect(useChatStore.getState().bySession[key].error).toBeTruthy();
    expect(queue()).toEqual([{ ...second, text: "检查附件" }, third]);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it.each(["remove", "cancel"])("continues after %s while the first item is waiting", async action => {
    const { editQueued, finishQueuedEdit, removeQueued } = useChatStore.getState();
    const [first, second, third] = initialQueue();
    second.computerUse = false;
    const state = useChatStore.getState();
    useChatStore.setState({ bySession: {
      ...state.bySession, [key]: { ...state.bySession[key], queue: [first, second, third] },
    } });
    const runId = "pending-edit-" + action;
    runRouting.set(runId, key);
    editQueued(first.id, "草稿");
    deliver([{
      runId, engine: tab.engine, sessionId: tab.sessionId,
      seq: 1, kind: "done", data: { usage: null },
    }]);
    expect(queue()[0].waitingForEdit).toBe(true);
    if (action === "remove") removeQueued(first.id, key);
    else finishQueuedEdit(first.id, false, key);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const sent = action === "remove" ? second : first;
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      prompt: sent.text, imagePaths: sent.images.length ? sent.images : null,
    }));
    expect(queue()).toEqual(action === "remove" ? [third] : [second, third]);
  });

  it("waits at the edited head on done and sends the saved prompt exactly once", async () => {
    const { editQueued, finishQueuedEdit } = useChatStore.getState();
    const [head, ...rest] = initialQueue();
    runRouting.set("active-run", key);
    editQueued(head.id, "");
    deliver([{
      runId: "active-run",
      engine: tab.engine,
      sessionId: tab.sessionId,
      seq: 1,
      kind: "done",
      data: { usage: null },
    }]);

    expect(useChatStore.getState().bySession[key].streaming).toBe(false);
    expect(queue()).toMatchObject([{ ...head, editText: "" }, ...rest]);
    expect(ipc.sendMessage).not.toHaveBeenCalled();

    editQueued(head.id, "检查测试代码");
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    finishQueuedEdit(head.id, true);

    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ sessionId: tab.sessionId, prompt: "检查测试代码" }),
    );
    expect(queue()).toEqual(rest);
  });
});

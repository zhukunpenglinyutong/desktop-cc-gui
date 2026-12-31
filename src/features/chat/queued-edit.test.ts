import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { clearSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import i18n from "@/lib/i18n";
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
    listPlanReviews: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    getAppSettings: vi.fn(async () => ({})),
    getCliConfig: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    resolveEnabledBuiltInAgent: vi.fn(),
    interruptSession: vi.fn(async () => true),
    sendMessage: vi.fn(async ({ runId }: { runId: string }) => ({ runId, sessionId: null })),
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

let turn = 0;
function finishTurn(sentRunId?: string) {
  const runId = sentRunId ?? `initial-${++turn}`;
  if (sentRunId) expect(runRouting.get(runId)).toBe(key);
  else runRouting.set(runId, key);
  deliver([{
    runId, engine: tab.engine, sessionId: tab.sessionId,
    seq: 1, kind: "done", data: { usage: null },
  }]);
}

async function sent(count: number) {
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(count));
  return vi.mocked(ipc.sendMessage).mock.calls[count - 1][0];
}

// Allow the released IPC and asynchronous before-turn hooks to finish before checking for a stray send.
const nextTask = () => new Promise<void>(resolve => setTimeout(resolve, 0));

function waitForHeadEdit(...following: string[]) {
  const { clearQueue, queueMessage, editQueued } = useChatStore.getState();
  clearQueue(key);
  queueMessage("A", ["a.png"]);
  for (const text of following) queueMessage(text, []);
  const id = queue()[0].id;
  editQueued(id, "A2", key);
  finishTurn();
  expect(queue()[0].waitingForEdit).toBe(true);
  return id;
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
      permission: "auto",
      engines: [],
      drafts: {},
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

  it.each(["original", "reordered", "closed first", "closed second"])("keeps each workspace's images with its prompt (%s tabs)", async order => {
    const { selectSession, moveTab, closeTab, send, finishQueuedEdit } = useChatStore.getState();
    const secondPath = "/tmp/another";
    await selectSession(tab.engine, tab.sessionId, tab.workspacePath);
    const id = waitForHeadEdit();
    const second = { ...tab, workspacePath: secondPath };
    await selectSession(tab.engine, tab.sessionId, secondPath);
    expect(useChatStore.getState().active).toMatchObject(tab);
    // Older saved layouts can have both tabs despite the selection guard.
    useChatStore.setState({ active: second, openTabs: [tab, second] });
    await send("B", ["b.png"], undefined, second);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    if (order === "reordered") moveTab(tab.engine, tab.sessionId, secondPath, 0);

    finishQueuedEdit(id, true, key, tab);
    const first = await sent(1);
    expect(first).toMatchObject({ ...tab, prompt: "A2", imagePaths: ["a.png"] });
    if (order === "closed first") closeTab(tab.engine, tab.sessionId, tab.workspacePath);
    if (order === "closed second") closeTab(tab.engine, tab.sessionId, secondPath);
    finishTurn(first.runId);
    await nextTask();
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    expect(queue()).toMatchObject([{ text: "B", images: ["b.png"], source: { workspacePath: secondPath } }]);
    if (order === "closed second") expect(queue()[0].manualOnly).toBe(true);
    // Only the confirmed history source can adopt the remaining prompt.
    const current = useChatStore.getState().bySession[key];
    useChatStore.setState(s => ({
      active: second, openTabs: [second],
      bySession: { ...s.bySession, [key]: { ...current, historySource: { workspacePath: secondPath } } },
    }));
    await useChatStore.getState().sendQueuedNow(queue()[0].id, key, second);
    expect(await sent(2)).toMatchObject({
      ...tab, workspacePath: secondPath, prompt: "B", imagePaths: ["b.png"],
    });
    expect(queue()).toEqual([]);
  });

  it.each([false, true])("preserves pending edits after a failed first turn and engine fallback (existing Claude tab: %s)", async existing => {
    const codex = { ...tab, sessionId: null };
    const claude = { ...codex, engine: "claude" };
    const from = sessionKey(codex.engine, null, tab.workspacePath);
    const to = sessionKey(claude.engine, null, tab.workspacePath);
    const engine = { enabled: true, available: true, supportsImages: true, permissions: [] };
    useChatStore.setState({
      active: codex,
      openTabs: existing ? [codex, claude] : [codex],
      engines: [{ ...engine, id: "codex" }, { ...engine, id: "claude" }],
      streamingByKey: { [from]: true },
      bySession: { [from]: { ...EMPTY_SESSION, streaming: true, turnStartedAt: Date.now() } },
      drafts: existing ? { [from]: "Codex draft", [to]: "Claude draft" } : { [from]: "Codex draft" },
    });
    const { queueMessage, editQueued, finishQueuedEdit, refreshEngines } = useChatStore.getState();
    if (existing) queueMessage("Claude Q", [], undefined, claude);
    queueMessage("A", ["a.png"]);
    queueMessage("B", []);
    const [a, b] = queue(from);
    editQueued(a.id, "A2", from);
    const runId = `failed-${++turn}`;
    runRouting.set(runId, from);
    deliver([{ runId, engine: "codex", sessionId: null, seq: 1, kind: "error", data: "400 invalid request" }]);
    expect(queue(from)[0].waitingForEdit).toBe(true);

    vi.mocked(ipc.listEngines).mockResolvedValueOnce([
      { ...engine, id: "codex", enabled: false }, { ...engine, id: "claude" },
    ]);
    await refreshEngines();
    const { activeEngine, drafts } = useChatStore.getState();
    expect(activeEngine).toBe("claude");
    if (existing) {
      expect(drafts[to]).toBe("Claude draft");
      expect(queue(to).map(item => item.text)).toEqual(["Claude Q"]);
    }
    expect(drafts[from]).toBe("Codex draft");
    expect(queue(from)).toMatchObject([{ ...a, editText: "A2", manualOnly: true }, { ...b, manualOnly: true }]);
    finishQueuedEdit(a.id, false, from);
    await nextTask();
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queue(from)).toMatchObject([a, b]);
    expect(queue(from)[0].editText).toBeUndefined();
  });

  it.each(["focus", "close", "reopen"])("respects tab lifetime while preparing an edited prompt (%s)", async action => {
    const { finishQueuedEdit, send, focusTab, closeTab, selectSession } = useChatStore.getState();
    const id = waitForHeadEdit("/review");
    const agent = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(agent.promise);
    selectSelectedBot(tab.workspacePath, tab.sessionId, {
      id: "builtin", name: "助手", source: "builtIn", avatar: { type: "emoji", value: "🤖" },
    });
    try {
      finishQueuedEdit(id, true, key);
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledTimes(1));
      if (action === "focus") {
        await send("C", []);
        focusTab(other.engine, other.sessionId, other.workspacePath);
      } else {
        closeTab(tab.engine, tab.sessionId, tab.workspacePath);
        if (action === "reopen") await selectSession(tab.engine, tab.sessionId, tab.workspacePath);
      }
      await nextTask();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
    } finally {
      agent.resolve({ id: "builtin", name: "助手", icon: null, prompt: "测试", promptHash: "test" });
      await nextTask();
      clearSelectedBot(tab.workspacePath, tab.sessionId);
    }
    if (action !== "focus") {
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(queue().map(item => item.text)).toEqual(["A2", "/review"]);
      return;
    }
    const first = await sent(1);
    expect(first).toMatchObject({ ...tab, prompt: expect.stringMatching(/^A2\n/), imagePaths: ["a.png"] });
    expect(queue().map(item => item.text)).toEqual(["/review", "C"]);
    finishTurn(first.runId);
    expect(await sent(2)).toMatchObject({ ...tab, prompt: "/review" });
    expect(queue().map(item => item.text)).toEqual(["C"]);
  });

  it.each(["save first", "ack first", "remove", "reorder", "stop again", "close"])(
    "invalidates send-now when the user changes the queue or tab during stop (%s)",
    async action => {
      const { sendQueuedNow, editQueued, finishQueuedEdit, removeQueued, moveQueued, interrupt,
        closeTab, selectSession, send } = useChatStore.getState();
      const [first, second, target] = initialQueue();
      const stop = Promise.withResolvers<boolean>();
      vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
      const pending = sendQueuedNow(target.id, key);
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(tab.sessionId));
      const editing = action === "save first" || action === "ack first";
      if (editing) editQueued(target.id, "A2", key);
      if (action === "save first") finishQueuedEdit(target.id, true, key);
      if (action === "remove") removeQueued(target.id, key);
      if (action === "reorder") moveQueued(target.id, "down", key);
      if (action === "stop again") await interrupt(tab);
      if (action === "close") closeTab(tab.engine, tab.sessionId, tab.workspacePath);
      stop.resolve(true);
      await pending;
      if (action === "ack first") finishQueuedEdit(target.id, true, key);
      if (action === "close") await selectSession(tab.engine, tab.sessionId, tab.workspacePath);
      await nextTask();

      expect(ipc.sendMessage).not.toHaveBeenCalled();
      const updated = editing ? { ...target, text: "A2" } : target;
      const expected = action === "remove" ? [first, second]
        : action === "reorder" ? [first, target, second] : [first, second, updated];
      expect(queue()).toMatchObject(expected);
      expect(useChatStore.getState().bySession[key].interrupted).toBe(true);
      if (action === "close") {
        await send("C", []);
        expect(await sent(1)).toMatchObject({ ...tab, prompt: "C" });
        expect(queue()).toMatchObject(expected);
        return;
      }

      const chosen = action === "remove" ? first : updated;
      await sendQueuedNow(chosen.id, key);
      expect(await sent(1)).toMatchObject({ ...tab, prompt: chosen.text });
      expect(queue()).toMatchObject(expected.filter(item => item.id !== chosen.id));
    },
  );

  it.each([false, true])("clears the capability error on removal and respects a later stop (stopped: %s)", async stopped => {
    const { clearQueue, queueMessage, send, interrupt, removeQueued, sendQueuedNow } = useChatStore.getState();
    clearQueue(key);
    queueMessage("A", [], { computerUse: true });
    queueMessage("B", []);
    finishTurn();
    expect(useChatStore.getState().bySession[key].error).toBeTruthy();
    await send("C", []);
    expect(queue().map(item => item.text)).toEqual(["A", "B", "C"]);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    const [blocked, next] = queue();
    if (stopped) await interrupt(tab);
    removeQueued(blocked.id, key);
    expect(useChatStore.getState().bySession[key].error).toBeFalsy();
    if (stopped) {
      await nextTask();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(queue().map(item => item.text)).toEqual(["B", "C"]);
      await sendQueuedNow(next.id, key);
    }
    expect(await sent(1)).toMatchObject({ ...tab, prompt: "B" });
    expect(queue().map(item => item.text)).toEqual(["C"]);
  });

  it.each(["permission", "close", "reopen", "focus"])(
    "rechecks the source of the edited images after a delayed beforeTurn hook (%s)", async action => {
      const get = useChatStore.getState;
      get().setPermission("bypass");
      const id = waitForHeadEdit();
      const gate = Promise.withResolvers<void>();
      const beforeTurn = vi.fn(() => gate.promise);
      const dispose = registerTurnHooks("test.queue-before-turn", { beforeTurn });
      try {
        get().finishQueuedEdit(id, true, key);
        await vi.waitFor(() => expect(beforeTurn).toHaveBeenCalledOnce());
        if (action === "permission") get().setPermission("manual");
        else if (action === "focus") get().focusTab(other.engine, other.sessionId, other.workspacePath);
        else {
          get().closeTab(tab.engine, tab.sessionId, tab.workspacePath);
          if (action === "reopen") await get().selectSession(tab.engine, tab.sessionId, tab.workspacePath);
        }
        expect(ipc.sendMessage).not.toHaveBeenCalled();
      } finally {
        gate.resolve();
        await nextTask();
        dispose();
      }
      if (action === "focus") {
        expect(await sent(1)).toMatchObject({ ...tab, prompt: "A2", permission: "bypass", imagePaths: ["a.png"] });
        expect(queue()).toHaveLength(0);
        return;
      }
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(queue()).toMatchObject([{ id, text: "A2", images: ["a.png"], manualOnly: true }]);
      expect(get().bySession[key].streaming).toBe(false);
      expect(get().bySession[key].messages.some(row => row.text === "A2")).toBe(false);
      if (action === "permission") expect(get().bySession[key].error).toBe(i18n.t("chat.queuePaused"));
    },
  );

  it.each([false, true])("shows a pause when permissions change while loading a preset (edited: %s)", async edited => {
    const get = useChatStore.getState;
    get().setPermission("bypass");
    get().clearQueue(key);
    get().queueMessage("A", ["a.png"]);
    const [target] = queue();
    if (edited) get().editQueued(target.id, "A2", key);
    const agent = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(agent.promise);
    selectSelectedBot(tab.workspacePath, tab.sessionId, {
      id: "builtin", name: "助手", source: "builtIn", avatar: { type: "emoji", value: "🤖" },
    });
    try {
      finishTurn();
      if (edited) get().finishQueuedEdit(target.id, true, key);
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce());
      get().setPermission("manual");
    } finally {
      agent.resolve({ id: "builtin", name: "助手", icon: null, prompt: "测试", promptHash: "test" });
      await nextTask();
      clearSelectedBot(tab.workspacePath, tab.sessionId);
    }
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queue()).toMatchObject([{ id: target.id, text: edited ? "A2" : "A", images: ["a.png"], manualOnly: true }]);
    expect(get().bySession[key].error).toBe(i18n.t("chat.queuePaused"));
    expect(get().bySession[key].streaming).toBe(false);
  });

  it("restores a queued prompt if its tab closes during before-turn preparation", async () => {
    const { clearQueue, queueMessage, closeTab, focusTab } = useChatStore.getState();
    clearQueue(key);
    queueMessage("first queued", ["one.png"]);
    const [first] = queue();
    finishTurn();
    expect(queue()).toHaveLength(0);
    closeTab(tab.engine, tab.sessionId, tab.workspacePath);
    focusTab(tab.engine, tab.sessionId, tab.workspacePath);
    await nextTask();
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queue()).toMatchObject([{ ...first, manualOnly: true }]);
    const session = useChatStore.getState().bySession[key];
    expect(session.streaming).toBe(false);
    expect(session.messages.some(row => row.text === first.text)).toBe(false);
  });

  it("requires a manual send after the previous turn ended while the editing tab was closed", async () => {
    const { editQueued, closeTab, selectSession, finishQueuedEdit, sendQueuedNow } = useChatStore.getState();
    const [head, ...rest] = initialQueue();
    editQueued(head.id, "A2", key);
    closeTab(tab.engine, tab.sessionId, tab.workspacePath);
    finishTurn();
    await nextTask();
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    await selectSession(tab.engine, tab.sessionId, tab.workspacePath);
    expect(queue()[0]).toMatchObject({ ...head, editText: "A2" });
    finishQueuedEdit(head.id, true, key);
    await nextTask();
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queue()[0]).toMatchObject({ ...head, text: "A2", manualOnly: true });
    await sendQueuedNow(head.id, key);
    expect(await sent(1)).toMatchObject({ ...tab, prompt: "A2" });
    expect(queue()).toMatchObject(rest);
  });

  it("sends a blocked computer-use task as a regular message with both images after conversion", async () => {
    const { removeQueued, editQueued, finishQueuedEdit } = useChatStore.getState();
    const [first, task, tail] = initialQueue();
    removeQueued(first.id, key);
    finishTurn();
    expect(queue()).toEqual([{ ...task, blocked: true }, tail]);
    expect(useChatStore.getState().bySession[key].error).toBeTruthy();

    editQueued(task.id, task.text, key, true);
    editQueued(task.id, "对比两张截图", key);
    expect(queue()[0]).toMatchObject({ ...task, editText: "对比两张截图", convertToText: true });
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    finishQueuedEdit(task.id, true, key);

    expect(await sent(1)).toMatchObject({
      ...tab, prompt: "对比两张截图", imagePaths: task.images, computerUse: false,
    });
    expect(useChatStore.getState().bySession[key].error).toBeFalsy();
    expect(queue()).toEqual([tail]);
  });

  it("keeps a computer-use command typed into a regular queued message as plain text", async () => {
    const { editQueued, finishQueuedEdit } = useChatStore.getState();
    const [first, ...rest] = initialQueue();
    const command = "/ccgui-cua 查看截图";
    editQueued(first.id, command, key);
    finishQueuedEdit(first.id, true, key);
    expect(queue()[0].computerUse).toBeFalsy();
    finishTurn();

    expect(await sent(1)).toMatchObject({ ...tab, prompt: command, computerUse: false });
    expect(queue()).toEqual(rest);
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
    expect(queue()).toEqual([{ ...second, text: "检查附件", blocked: true }, third]);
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

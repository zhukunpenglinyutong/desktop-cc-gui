import { engineDeps, resetStore, WS } from "../chat-store-test-fixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SendResult } from "@/lib/ipc";
import * as hooks from "@/features/plugins/runtime/hooks";
import * as computerUse from "../computer-use";
import { sessionKey, useChatStore } from "../store";
import { EMPTY_ATTACHMENTS, NO_ATTACHMENT_MOVES } from "./attachments";
import { handleEngineEvents, optimisticMeta, type ChatEngineEvent } from "./engine-events";
import * as lifecycle from "./engine-lifecycle";
import { publishModelDecision } from "./model-resolution";
import { forgetBinding } from "./selection-persistence";
import { EMPTY_SESSION, runRouting } from "./stream";

const get = useChatStore.getState;
const pending = { engine: "claude", sessionId: null, workspacePath: WS };
const native = { ...pending, sessionId: "retry-session" };
const key = sessionKey("claude", null, WS);
const nativeKey = sessionKey("claude", native.sessionId, WS);
const requests = () => vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request);
const queue = (owner = nativeKey) => get().bySession[owner].queue;
const ids = (owner = nativeKey) => queue(owner).map(item => item.id);

function emit(runId: string, kind: ChatEngineEvent["kind"], data: unknown, seq = 1, sessionId: string | null = native.sessionId) {
  handleEngineEvents([{ engine: "claude", runId, sessionId, seq, kind, data }], engineDeps());
}

function openNative() {
  const meta = { ...optimisticMeta("claude", native.sessionId, WS, "saved"), provider: "A" };
  useChatStore.setState({ active: native, openTabs: [native], sessions: [meta],
    bySession: { [nativeKey]: { ...EMPTY_SESSION, activeProvider: "A" } } });
  return meta;
}

beforeEach(() => {
  resetStore();
  forgetBinding(nativeKey);
  vi.clearAllMocks();
  Object.assign(ipc, { setCurrentProvider: vi.fn(async () => {}) });
  vi.mocked(ipc.sendMessage).mockImplementation(async request => ({
    runId: request.runId!, sessionId: request.sessionId,
  }));
  vi.mocked(ipc.interruptSession).mockResolvedValue(true);
  useChatStore.setState({
    active: pending, openTabs: [pending], sessions: [], providers: { claude: "A" },
    models: {}, engines: [], workspaces: [], actionError: null,
    composerAttachments: {}, composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    refreshSessionUsage: vi.fn(async () => {}),
  });
});

afterEach(() => {
  for (const [runId, owner] of [...runRouting]) {
    emit(runId, "done", { usage: null }, 10, owner === nativeKey ? native.sessionId : null);
  }
  vi.restoreAllMocks();
});

describe("first launch ownership", () => {
  it.each([false, true])("returns the rejected A row to B without consuming B's composer or queue (computer use %s)", async computer => {
    vi.spyOn(computerUse, "computerUseRefusalKey").mockReturnValue(null);
    const ack = Promise.withResolvers<SendResult>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
    const sending = get().send("原文 🙂", ["original.png"], { computerUse: computer });
    await vi.waitFor(() => expect(requests()).toHaveLength(1));
    await get().setProvider("claude", "B");
    get().setDraft(key, "new draft");
    get().setComposerAttachments(key, { ...EMPTY_ATTACHMENTS, images: ["new.png"] });
    get().queueMessage("later", ["later.png"]);
    const before = ids(key);
    expect(requests()).toHaveLength(1);
    ack.reject(Error("CCGUI_PROVIDER_NOT_FOUND: A"));
    expect(await sending).toBe(false);
    expect(requests()).toHaveLength(1);
    expect(get().bySession[key].error).toBeTruthy();
    expect(get().bySession[key].messages).toMatchObject([{ role: "user", text: "原文 🙂", images: ["original.png"] }]);
    expect(Object.keys(get().bySession)).toEqual([key]);
    get().dismissSessionError(key);
    expect(await get().resendLastUser(key)).toBe(true);
    expect(requests()).toMatchObject(["A", "B"].map(providerId => ({
      providerId, sessionId: null, prompt: "原文 🙂", imagePaths: ["original.png"], computerUse: computer,
    })));
    expect(get().drafts[key]).toBe("new draft");
    expect(get().composerAttachments[key].images).toEqual(["new.png"]);
    expect(ids(key)).toEqual(before);
  });

  it("preserves a successful B conversation when the detached A failure arrives later", async () => {
    const ack = Promise.withResolvers<SendResult>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise)
      .mockImplementationOnce(async request => ({ runId: request.runId!, sessionId: native.sessionId }));
    const sending = get().send("from A", ["a.png"]);
    await vi.waitFor(() => expect(requests()).toHaveLength(1));
    await get().setProvider("claude", "B");
    expect(await get().send("from B", ["b.png"])).toBe(true);
    emit(requests()[1].runId!, "delta", "reply");
    emit(requests()[1].runId!, "done", { usage: null }, 2);
    const before = get().bySession[nativeKey].messages;
    expect(before.map(row => row.text)).toEqual(["from B", "reply"]);
    ack.reject(Error("CCGUI_PROVIDER_NOT_FOUND: A"));
    expect(await sending).toBe(false);
    expect(get().bySession[nativeKey].messages.slice(0, 2)).toEqual(before);
    expect(requests()).toHaveLength(2);
    expect(await get().resendLastUser(nativeKey)).toBe(true);
    expect(requests()[2]).toMatchObject({
      prompt: "from A", imagePaths: ["a.png"], providerId: "B", sessionId: native.sessionId,
    });
  });

  it("does not hand a closed launch to another tab reusing its pending key", async () => {
    const ack = Promise.withResolvers<SendResult>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
    const sending = get().send("closed", ["closed.png"]);
    await vi.waitFor(() => expect(requests()).toHaveLength(1));
    get().closeTab("claude", null, WS);
    get().startNewChat(WS, "claude");
    get().setDraft(key, "new conversation");
    ack.reject(Error("launch refused"));
    expect(await sending).toBe(false);
    expect(get().drafts[key]).toBe("new conversation");
    expect(await get().resendLastUser(key)).toBe(false);
    expect(requests()).toHaveLength(1);
  });

  it("settles the native owner after an announcement and pending-key reuse", async () => {
    const ack = Promise.withResolvers<SendResult>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
    const sending = get().send("old", ["old.png"]);
    await vi.waitFor(() => expect(requests()).toHaveLength(1));
    emit(requests()[0].runId!, "session", native.sessionId);
    get().startNewChat(WS, "claude");
    await get().send("replacement", ["new.png"]);
    const replacement = get().bySession[key];
    ack.reject(Error("launch failed"));
    expect(await sending).toBe(false);
    expect(get().bySession[nativeKey]).toMatchObject({
      streaming: false, messages: [{ text: "old", images: ["old.png"] }], error: "launch failed",
    });
    expect(get().streamingByKey[nativeKey]).toBeFalsy();
    expect(get().bySession[key]).toBe(replacement);
    expect(runRouting.get(requests()[1].runId!)).toBe(key);
    expect(requests()).toHaveLength(2);
  });

  it("does not turn an uncertain delivery into a retry on the new channel", async () => {
    const ack = Promise.withResolvers<SendResult>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
    const sending = get().send("uncertain", ["one.png"]);
    await vi.waitFor(() => expect(requests()).toHaveLength(1));
    await get().setProvider("claude", "B");
    ack.reject(Error("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN"));
    expect(await sending).toBe(false);
    expect(get().bySession[key].deliveryUncertain).toBe(true);
    expect(get().bySession[key].error).toBeTruthy();
    expect(await get().resendLastUser(key)).toBe(false);
    expect(requests()).toHaveLength(1);
  });
});

describe("send now", () => {
  async function enqueue(owner = nativeKey) {
    if (owner === nativeKey) openNative();
    expect(await get().send("first", ["first.png"])).toBe(true);
    get().queueMessage("keep", ["keep.png"]);
    get().queueMessage("selected", ["selected.png"]);
    get().queueMessage("last", []);
    return ids(owner);
  }

  function expectSelected(remaining: string[], firstSession: string | null = native.sessionId) {
    expect(requests()).toMatchObject([
      { prompt: "first", imagePaths: ["first.png"], sessionId: firstSession, providerId: "A" },
      { prompt: "selected", imagePaths: ["selected.png"], sessionId: native.sessionId, providerId: "A" },
    ]);
    expect(ids()).toEqual(remaining);
  }

  it("6a follows the chosen id to the tab announced during Stop, even after reordering", async () => {
    const [keep, selected, last] = await enqueue(key);
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const now = get().sendQueuedNow(selected);
    emit(requests()[0].runId!, "session", native.sessionId);
    expect(get().active?.sessionId).toBe(native.sessionId);
    get().moveQueued(selected, "up");
    stop.resolve(true);
    expect(await now).toBe(true);
    expectSelected([keep, last], null);
    expect(get().bySession[key]).toBeUndefined();
  });

  it("6b joins the in-flight standalone Stop and consumes a double click once", async () => {
    const [keep, selected, last] = await enqueue();
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const stopping = get().interrupt();
    const first = get().sendQueuedNow(selected);
    const second = get().sendQueuedNow(selected);
    await Promise.resolve();
    expect(requests()).toHaveLength(1);
    stop.resolve(true);
    await stopping;
    expect(await Promise.all([first, second])).toEqual([true, false]);
    expectSelected([keep, last]);
    expect(vi.mocked(ipc.interruptSession).mock.calls.flat()).toEqual([native.sessionId, requests()[0].runId]);
  });

  it("6c accepts the selection after reload confirms the run has gone", async () => {
    const [keep, selected, last] = await enqueue();
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    await get().reloadSession(get().sessions[0]);
    expect(ipc.liveRuns).toHaveBeenCalledWith([requests()[0].runId]);
    expect(get().bySession[nativeKey].activeRunId).toBeUndefined();
    expect(await get().sendQueuedNow(selected)).toBe(true);
    expectSelected([keep, last]);
    expect(ipc.interruptSession).not.toHaveBeenCalled();
  });

  it.each(["remove", "reorder", "source change", "stop only"])("rechecks the queue after %s during Stop", async action => {
    const [keep, selected, last] = await enqueue();
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const result = action === "stop only" ? get().interrupt() : get().sendQueuedNow(selected);
    if (action === "remove") get().removeQueued(selected);
    if (action === "reorder") get().moveQueued(selected, "down");
    if (action === "source change") {
      useChatStore.setState({ sessions: [{ ...get().sessions[0], remote: true, remotePath: "/different" }] });
    }
    stop.resolve(true);
    if (action === "reorder") {
      expect(await result).toBe(true);
      expectSelected([keep, last]);
    } else {
      expect(await result).toBe(action === "stop only" ? undefined : false);
      expect(requests()).toHaveLength(1);
      expect(ids()).toEqual(action === "remove" ? [keep, last] : [keep, selected, last]);
    }
  });

  it("keeps the selection after a refused Stop and releases its click for a later attempt", async () => {
    const [keep, selected, last] = await enqueue();
    vi.mocked(ipc.interruptSession).mockRejectedValueOnce(Error("unavailable")).mockResolvedValueOnce(false);
    expect(await get().sendQueuedNow(selected)).toBe(false);
    expect(requests()).toHaveLength(1);
    expect(ids()).toEqual([keep, selected, last]);
    expect(await get().sendQueuedNow(selected)).toBe(true);
    expectSelected([keep, last]);
  });

  it("restores only a refused selection and leaves the other ids queued", async () => {
    const [keep, selected, last] = await enqueue();
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
    expect(await get().sendQueuedNow(selected)).toBe(false);
    expectSelected([keep, last]);
    expect(get().drafts[nativeKey]).toBe("selected");
    expect(get().composerAttachments[nativeKey].images).toEqual(["selected.png"]);
  });

  it("does not drain the head when the selected launch itself fails", async () => {
    const [keep, selected, last] = await enqueue();
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(Error("CCGUI_PROVIDER_NOT_FOUND: A"));
    expect(await get().sendQueuedNow(selected)).toBe(false);
    expectSelected([keep, last]);
    expect(get().bySession[nativeKey].messages.at(-1)).toMatchObject({ text: "selected", images: ["selected.png"] });
    expect(await get().resendLastUser(nativeKey)).toBe(true);
    expect(requests().map(request => request.prompt)).toEqual(["first", "selected", "selected"]);
    expect(ids()).toEqual([keep, last]);
  });
});

it("replays the other client's prefix once after the local beforeTurn loses the follow-up", async () => {
  openNative();
  const gate = Promise.withResolvers<void>();
  const dispose = hooks.registerTurnHooks("test.preparation", { beforeTurn: () => gate.promise });
  vi.mocked(ipc.sendMessage).mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
  const local = get().send("desktop", ["desktop.png"]);
  try {
    emit("mobile", "launch", {});
    emit("mobile", "session", native.sessionId, 2);
    emit("mobile", "delta", "Hello", 3);
    expect(requests()).toHaveLength(0);
    gate.resolve();
    expect(await local).toBe(false);
    emit("mobile", "delta", "World", 4);
    emit("mobile", "done", { usage: null }, 5);
    expect(get().bySession[nativeKey].messages.map(row => row.text)).toEqual(["HelloWorld"]);
    expect(get().drafts[nativeKey]).toBe("desktop");
    expect(get().composerAttachments[nativeKey].images).toEqual(["desktop.png"]);
    expect(requests()).toHaveLength(1);
  } finally {
    gate.resolve();
    dispose();
    await local;
  }
});

it("ends a failed beforeTurn exactly once after restoring local input", async () => {
  openNative();
  const finish = vi.spyOn(lifecycle, "finishPreparation");
  vi.spyOn(hooks, "collectBeforeTurnContributions").mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
  expect(await get().send("unsent", ["one.png"])).toBe(false);
  expect(requests()).toHaveLength(0);
  expect(finish).toHaveBeenCalledExactlyOnceWith(nativeKey, expect.any(String), "rejected", expect.anything());
  expect(get().bySession[nativeKey]).toMatchObject({ streaming: false, messages: [] });
  expect(get().drafts[nativeKey]).toBe("unsent");
  expect(get().composerAttachments[nativeKey].images).toEqual(["one.png"]);
});

it("cancels a stopped preparation once even if its hook finishes after the replacement", async () => {
  openNative();
  const gate = Promise.withResolvers<void>();
  const finish = vi.spyOn(lifecycle, "finishPreparation");
  const dispose = hooks.registerTurnHooks("test.stopped-preparation", { beforeTurn: vi.fn().mockReturnValueOnce(gate.promise) });
  const first = get().send("stopped", []);
  try {
    const runId = get().bySession[nativeKey].activeRunId!;
    await get().interrupt();
    expect(finish).toHaveBeenCalledExactlyOnceWith(nativeKey, runId, "cancelled", expect.anything());
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "receipt-id", sessionId: native.sessionId });
    expect(await get().send("replacement", [])).toBe(true);
    gate.resolve();
    expect(await first).toBe(false);
    expect(finish).toHaveBeenCalledTimes(2);
    expect(finish).toHaveBeenLastCalledWith(nativeKey, requests()[0].runId, "accepted", expect.anything());
    expect(requests().map(r => r.prompt)).toEqual(["replacement"]);
    expect(get().bySession[nativeKey].activeRunId).toBe("receipt-id");
    expect(runRouting.get("receipt-id")).toBe(nativeKey);
    expect(runRouting.has(requests()[0].runId!)).toBe(false);
  } finally {
    gate.resolve();
    dispose();
    await first;
  }
});

it.each(["send", "queue", "retry"])("uses the committed picker model for %s", async method => {
  openNative();
  await get().setModel("claude", "old", false);
  if (method === "retry") {
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(Error("rejected"));
    expect(await get().send("chosen", ["one.png"])).toBe(false);
  }
  const dispose = publishModelDecision({
    key: nativeKey, workspacePath: WS, engine: "claude", provider: "A", input: "old", output: "current", revision: 1,
  });
  try {
    if (method === "queue") {
      get().queueMessage("chosen", ["one.png"]);
      expect(await get().sendQueuedNow(ids()[0])).toBe(true);
    } else if (method === "retry") {
      expect(await get().resendLastUser(nativeKey)).toBe(true);
    } else {
      expect(await get().send("chosen", ["one.png"])).toBe(true);
    }
    expect(requests().at(-1)).toMatchObject({
      sessionId: native.sessionId, providerId: "A", model: "current", prompt: "chosen", imagePaths: ["one.png"],
    });
    expect(ipc.rememberSessionModel).toHaveBeenLastCalledWith("claude", native.sessionId, "current", "A");
  } finally {
    dispose();
  }
});

it("remembers m2 under the confirmed A binding before the first catalog update", async () => {
  useChatStore.setState({ models: { claude: "m1" } });
  const saved = { ...optimisticMeta("claude", native.sessionId, WS, "saved"), provider: "A", model: "m1" };
  vi.mocked(ipc.rememberSessionModel).mockImplementationOnce(async (_engine, _sessionId, model, provider) => {
    if (provider === saved.provider) saved.model = model;
  });
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async request => ({ runId: request.runId!, sessionId: native.sessionId }));
  await get().send("first", []);
  expect(ipc.bindSessionProviderIfAbsent).toHaveBeenCalledExactlyOnceWith("claude", native.sessionId, "A", "m1");
  emit(requests()[0].runId!, "done", { usage: null });
  expect(get().sessions[0]?.provider).toBeFalsy();
  await get().setModel("claude", "m2", false);
  await get().send("second", []);
  expect(ipc.rememberSessionModel).toHaveBeenCalledWith("claude", native.sessionId, "m2", "A");
  expect(ipc.bindSessionProviderIfAbsent).toHaveBeenCalledTimes(1);
  emit(requests()[1].runId!, "done", { usage: null });
  vi.mocked(ipc.listSessions).mockResolvedValueOnce([saved]);
  await get().refreshSessions();
  get().closeTab("claude", native.sessionId, WS);
  await get().selectSession("claude", native.sessionId, WS);
  expect(await get().send("reopened", [])).toBe(true);
  expect(requests().map(request => request.model)).toEqual(["m1", "m2", "m2"]);
  expect(requests().map(request => request.providerId)).toEqual(["A", "A", "A"]);
});

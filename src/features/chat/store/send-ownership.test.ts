import { WS, engineDeps, resetStore } from "../chat-store-test-fixture";
import { beforeEach, expect, it, vi } from "vitest";
import { ipc, type SendResult } from "@/lib/ipc";
import { sessionKey, useChatStore } from "../store";
import { handleEngineEvents } from "./engine-events";
import { EMPTY_ATTACHMENTS, NO_ATTACHMENT_MOVES } from "./attachments";
import { runRouting } from "./stream";

const pending = { engine: "grok", workspacePath: WS, sessionId: null };
const key = sessionKey("grok", null, WS);

beforeEach(() => {
  resetStore();
  useChatStore.setState({
    activeEngine: "grok",
    active: pending,
    openTabs: [pending],
    composerAttachments: {},
    composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    sessions: [],
  });
});

it.each(["old-first", "new-first"])("keeps the replacement draft and attachments on a reused pending key (%s)", async order => {
  const oldAck = Promise.withResolvers<SendResult>();
  const newAck = Promise.withResolvers<SendResult>();
  vi.mocked(ipc.sendMessage)
    .mockReturnValueOnce(oldAck.promise)
    .mockReturnValueOnce(newAck.promise);
  const oldId = "cancelled-" + order;
  const newId = "replacement-" + order;
  const state = useChatStore.getState();
  const old = state.send("原请求", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  await state.interrupt();
  const replacement = state.send("下一轮", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
  state.setDraft(key, "保留草稿 🙂");
  state.setComposerAttachments(key, { ...EMPTY_ATTACHMENTS, images: ["next.png"] });
  const finishOld = async () => {
    oldAck.resolve({ runId: oldId, sessionId: "retired" });
    expect(await old).toBe(false);
    expect(ipc.interruptSession).toHaveBeenCalledWith(oldId);
    handleEngineEvents([{
      runId: oldId, engine: "grok", sessionId: "retired", seq: 1, kind: "session", data: "retired",
    }], engineDeps());
    expect(runRouting.has(oldId)).toBe(false);
  };
  const finishNew = async () => {
    newAck.resolve({ runId: newId, sessionId: "current" });
    expect(await replacement).toBe(true);
  };

  try {
    if (order === "old-first") {
      await finishOld();
      expect(useChatStore.getState().active).toEqual({
        ...pending, launchId: vi.mocked(ipc.sendMessage).mock.calls[1][0].runId,
      });
      expect(useChatStore.getState().drafts[key]).toBe("保留草稿 🙂");
      expect(useChatStore.getState().composerAttachments[key].images).toEqual(["next.png"]);
      await finishNew();
    } else {
      await finishNew();
      await finishOld();
    }
    const latest = useChatStore.getState();
    expect(latest.active?.sessionId).toBe("current");
    expect(latest.openTabs).toEqual([expect.objectContaining({ sessionId: "current" })]);
    expect(latest.drafts).toEqual({ "grok/current": "保留草稿 🙂" });
    expect(latest.composerAttachments["grok/current"].images).toEqual(["next.png"]);
    expect(latest.bySession["grok/retired"]).toBeUndefined();
    expect(latest.bySession["grok/current"].streaming).toBe(true);
    expect(runRouting.get(newId)).toBe("grok/current");
    expect(ipc.interruptSession).not.toHaveBeenCalledWith(newId);
  } finally {
    oldAck.resolve({ runId: oldId, sessionId: "retired" });
    newAck.resolve({ runId: newId, sessionId: "current" });
    await Promise.all([old, replacement]);
    handleEngineEvents([{
      runId: newId, engine: "grok", sessionId: "current", seq: 1, kind: "done", data: { usage: null },
    }], engineDeps());
  }
});

it("leaves a reused pending key alone after the session event already moved its owner", async () => {
  const ack = Promise.withResolvers<SendResult>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
  const state = useChatStore.getState();
  const sending = state.send("第一轮", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const sessionId = "announced";
  const event = { runId, engine: "grok", sessionId, seq: 1 };
  try {
    handleEngineEvents([{ ...event, kind: "session", data: sessionId }], engineDeps());
    expect(useChatStore.getState().active?.sessionId).toBe(sessionId);
    state.startNewChat(WS, "grok");
    state.setDraft(key, "新的草稿");
    state.setComposerAttachments(key, { ...EMPTY_ATTACHMENTS, images: ["pending.png"] });
    const before = useChatStore.getState();
    expect(before.active?.sessionId).toBeNull();
    ack.resolve({ runId, sessionId });
    expect(await sending).toBe(true);
    const after = useChatStore.getState();
    expect(after.active).toBe(before.active);
    expect(after.openTabs).toEqual(before.openTabs);
    expect(after.drafts).toEqual({ [key]: "新的草稿" });
    expect(after.composerAttachments[key].images).toEqual(["pending.png"]);
    expect(after.bySession["grok/announced"]).toBe(before.bySession["grok/announced"]);
    expect(runRouting.get(runId)).toBe("grok/announced");
  } finally {
    ack.resolve({ runId, sessionId });
    await sending;
    handleEngineEvents([{ ...event, kind: "done", seq: 2, data: { usage: null } }], engineDeps());
  }
});

it("settles the announced tab on launch failure without disturbing a later send", async () => {
  const first = Promise.withResolvers<SendResult>();
  const second = Promise.withResolvers<SendResult>();
  vi.mocked(ipc.sendMessage)
    .mockReturnValueOnce(first.promise)
    .mockReturnValueOnce(second.promise);
  const state = useChatStore.getState();
  const sending = state.send("A", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const sessionId = "first";
  handleEngineEvents([{
    runId, engine: "grok", sessionId, seq: 1, kind: "session", data: sessionId,
  }], engineDeps());
  state.startNewChat(WS, "grok");
  const next = state.send("B", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
  const newRun = vi.mocked(ipc.sendMessage).mock.calls[1][0].runId!;
  try {
    first.reject(new Error("launch A failed"));
    expect(await sending).toBe(false);
    const after = useChatStore.getState();
    expect(after.bySession["grok/first"].streaming).toBe(false);
    expect(after.streamingByKey["grok/first"]).toBeFalsy();
    expect(after.bySession["grok/first"].error).toContain("launch A failed");
    expect(after.bySession[key].streaming).toBe(true);
    expect(after.streamingByKey[key]).toBe(true);
    expect(runRouting.get(newRun)).toBe(key);
    expect(runRouting.has(runId)).toBe(false);
  } finally {
    second.resolve({ runId: newRun, sessionId: "second" });
    await next;
    handleEngineEvents([{
      runId: newRun, engine: "grok", sessionId: "second", seq: 1, kind: "done", data: { usage: null },
    }], engineDeps());
  }
});

it("does not re-adopt a reused draft after Stop on an announced session while the launch is unacknowledged", async () => {
  const ack = Promise.withResolvers<SendResult>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
  const state = useChatStore.getState();
  const sending = state.send("先发", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const sessionId = "early-session";
  const event = { runId, engine: "grok", sessionId, seq: 1 };
  handleEngineEvents([{ ...event, kind: "session", data: sessionId }], engineDeps());
  expect(useChatStore.getState().active?.sessionId).toBe(sessionId);
  await state.interrupt();
  state.startNewChat(WS, "grok");
  state.setDraft(key, "属于新对话");
  state.setComposerAttachments(key, { ...EMPTY_ATTACHMENTS, images: ["new.png"] });
  ack.resolve({ runId, sessionId });
  const accepted = await sending;
  const latest = useChatStore.getState();
  expect(latest.active?.sessionId).toBeNull();
  expect(latest.openTabs).toHaveLength(2);
  expect(latest.drafts[key]).toBe("属于新对话");
  expect(latest.composerAttachments[key]?.images).toEqual(["new.png"]);
  expect(latest.bySession["grok/early-session"].interrupted).toBe(true);
  expect(accepted).toBe(false);
  expect(runRouting.has(runId)).toBe(false);
});

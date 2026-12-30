import { WS, engineDeps, resetStore } from "../chat-store-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { clearSelectedBot, getSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { getAutoCompactSettings, setAutoCompactThreshold } from "../auto-compact-context";
import { sessionKey, useChatStore } from "../store";
import { EMPTY_ATTACHMENTS, NO_ATTACHMENT_MOVES } from "./attachments";
import { handleEngineEvents } from "./engine-events";
import { sessionContributionScope } from "./session-contributions";
import { EMPTY_SESSION, routeRun, runRouting } from "./stream";

const pending = { engine: "grok", sessionId: null, workspacePath: WS, provider: "custom", effort: "high" } as const;
const native = { engine: "grok", sessionId: "first", workspacePath: WS };
const pendingKey = sessionKey("grok", null, WS);
const nativeKey = sessionKey("grok", "first", WS);
const scope = sessionContributionScope("grok", null, WS);
const bot = { id: "draft-bot", name: "草稿助手", avatar: { type: "emoji", value: "🍊" } } as const;

function announce(runId: string, seq: number) {
  handleEngineEvents([{
    runId, engine: "grok", sessionId: "first", seq, kind: "session", data: "first",
  }], engineDeps());
}

beforeEach(() => {
  resetStore();
  useChatStore.setState({
    activeEngine: "grok",
    active: pending,
    openTabs: [pending],
    sessions: [],
    composerAttachments: {},
    composerAttachmentMoves: NO_ATTACHMENT_MOVES,
  });
});

afterEach(() => {
  clearSelectedBot(WS, null);
  clearSelectedBot(WS, "first");
  for (const runId of runRouting.keys()) {
    handleEngineEvents([{
      runId, engine: "grok", sessionId: "first", seq: 9, kind: "done", data: { usage: null },
    }], engineDeps());
  }
});

it.each(["repeat", "resumed", "observed"])("a %s native announcement cannot claim another draft", mode => {
  const runId = "owner-" + mode;
  if (mode === "repeat") {
    routeRun(runId, pendingKey);
    announce(runId, 1);
    expect(useChatStore.getState().active?.sessionId).toBe("first");
  } else if (mode === "resumed") {
    routeRun(runId, nativeKey);
  }
  useChatStore.setState({
    active: pending,
    openTabs: [native, pending],
    bySession: { [pendingKey]: EMPTY_SESSION, [nativeKey]: EMPTY_SESSION },
    sessionContributions: { [scope]: { remembered: {}, resets: {}, overflowed: true } },
  });
  const state = useChatStore.getState();
  state.setDraft(pendingKey, "待发 🙂");
  state.setComposerAttachments(pendingKey, { ...EMPTY_ATTACHMENTS, images: ["wait.png"] });
  selectSelectedBot(WS, null, bot);
  setAutoCompactThreshold(pendingKey, 37);
  const before = useChatStore.getState();
  announce(runId, 2);
  const after = useChatStore.getState();
  expect(after.active).toBe(before.active);
  expect(after.openTabs).toEqual(before.openTabs);
  expect(after.drafts).toEqual({ [pendingKey]: "待发 🙂" });
  expect(after.composerAttachments[pendingKey].images).toEqual(["wait.png"]);
  expect(after.sessionContributions).toBe(before.sessionContributions);
  expect(getSelectedBot(WS, "first")).toBeNull();
  expect(getSelectedBot(WS, null)?.id).toBe(bot.id);
  expect(getAutoCompactSettings(pendingKey).threshold).toBe(37);
  expect(getAutoCompactSettings(nativeKey).threshold).toBe(80);
  expect(runRouting.get(runId)).toBe(nativeKey);
});

it.each(["event", "ack"])("migrates the owner's settings exactly once on %s", async mode => {
  const runId = "first-" + mode;
  selectSelectedBot(WS, null, bot);
  setAutoCompactThreshold(pendingKey, 61);
  if (mode === "event") {
    routeRun(runId, pendingKey);
    announce(runId, 1);
  } else {
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: "first" });
    expect(await useChatStore.getState().send("/test", [])).toBe(true);
  }
  const adopted = useChatStore.getState().active;
  expect(adopted?.sessionId).toBe("first");
  expect(adopted?.effort).toBeUndefined();
  expect(adopted?.provider).toBe(mode === "event" ? undefined : "custom");
  expect(getSelectedBot(WS, "first")?.id).toBe(bot.id);
  expect(getSelectedBot(WS, null)).toBeNull();
  expect(getAutoCompactSettings(nativeKey).threshold).toBe(61);
  setAutoCompactThreshold(pendingKey, 48);
  announce(runId, 2);
  expect(getAutoCompactSettings(pendingKey).threshold).toBe(48);
  expect(getAutoCompactSettings(nativeKey).threshold).toBe(61);
});

it("does not persist another turn's selection after its acknowledgement won the race", async () => {
  vi.mocked(ipc.bindSessionProviderIfAbsent).mockClear();
  const picked = { ...pending, model: "chosen" };
  useChatStore.setState({ active: picked, openTabs: [picked] });
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({
    runId: runId!, sessionId: "first",
  }));
  await useChatStore.getState().send("first", []);
  const id = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  announce(id, 1);
  handleEngineEvents([{
    runId: id, engine: "grok", sessionId: "first", seq: 2, kind: "done", data: { usage: null },
  }], engineDeps());
  expect(ipc.bindSessionProviderIfAbsent).toHaveBeenCalledExactlyOnceWith("grok", "first", "custom", "chosen");
  expect(ipc.rememberSessionProvider).not.toHaveBeenCalled();
  expect(ipc.rememberSessionModel).not.toHaveBeenCalled();
  expect(ipc.rememberSessionEffort).toHaveBeenCalledWith("grok", "first", "high");
  vi.mocked(ipc.rememberSessionEffort).mockClear();
  useChatStore.setState({ models: {}, efforts: {}, providers: {} });
  useChatStore.getState().startNewChat(WS, "grok");
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
    handleEngineEvents([{
      runId: runId!, engine: "grok", sessionId: "second", seq: 1, kind: "session", data: "second",
    }], engineDeps());
    return { runId: runId!, sessionId: "second" };
  });
  await useChatStore.getState().send("second", []);
  expect(ipc.bindSessionProviderIfAbsent).toHaveBeenCalledTimes(1);
  expect(ipc.rememberSessionModel).not.toHaveBeenCalledWith("grok", "second", "chosen");
  expect(ipc.rememberSessionProvider).not.toHaveBeenCalledWith("grok", "second", "custom");
  expect(ipc.rememberSessionEffort).not.toHaveBeenCalledWith("grok", "second", "high");
});

it("moves unflushed deltas when the acknowledgement adopts a session", async () => {
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
    handleEngineEvents([{
      runId: runId!, engine: "grok", sessionId: null, seq: 1, kind: "delta", data: "前🙂",
    }], engineDeps());
    return { runId: runId!, sessionId: "first" };
  });
  await useChatStore.getState().send("test", []);
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const event = { engine: "grok", sessionId: "first", runId };
  handleEngineEvents([
    { ...event, seq: 2, kind: "delta", data: "后" },
    { ...event, seq: 3, kind: "done", data: { usage: null } },
  ], engineDeps());
  const after = useChatStore.getState();
  expect(after.bySession[nativeKey].messages.at(-1)?.text).toBe("前🙂后");
  expect(after.bySession[pendingKey]).toBeUndefined();
});

it.each(["ack", "event"])("clears retry state on the first delta after %s", async mode => {
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
    handleEngineEvents([{
      runId: runId!, engine: "grok", sessionId: null, seq: 1, kind: "retry", data: { attempt: 1, max: 3 },
    }], engineDeps());
    if (mode === "event") announce(runId!, 2);
    return { runId: runId!, sessionId: "first" };
  });
  await useChatStore.getState().send("test", []);
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  expect(useChatStore.getState().retryingByKey[nativeKey]).toBe(true);
  handleEngineEvents([{
    runId, engine: "grok", sessionId: "first", seq: 3, kind: "delta", data: "OK",
  }], engineDeps());
  const after = useChatStore.getState();
  expect(after.retryingByKey[nativeKey]).toBeFalsy();
  expect(after.bySession[nativeKey].retry).toBeNull();
});

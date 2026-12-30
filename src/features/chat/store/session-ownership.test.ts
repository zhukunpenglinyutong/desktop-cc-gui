import { WS, engineDeps, resetStore } from "../chat-store-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { clearSelectedBot, getSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { getAutoCompactSettings, setAutoCompactThreshold } from "../auto-compact-context";
import { sessionKey, useChatStore } from "../store";
import { EMPTY_ATTACHMENTS, NO_ATTACHMENT_MOVES } from "./attachments";
import { handleEngineEvents, optimisticMeta } from "./engine-events";
import { sessionContributionScope } from "./session-contributions";
import { EMPTY_SESSION, releaseDetachedLaunch, routeRun, runRouting, trackUnackedSend, untrackRun } from "./stream";
import { confirmedBinding, forgetBinding } from "./selection-persistence";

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
  forgetBinding(nativeKey);
  clearSelectedBot(WS, null);
  clearSelectedBot(WS, "first");
  for (const runId of runRouting.keys()) {
    handleEngineEvents([{
      runId, engine: "grok", sessionId: "first", seq: 9, kind: "done", data: { usage: null },
    }], engineDeps());
  }
});

it.each(["inserted", "conflict", "failure", "closed", "switched", "archived", "listed"])("confirms only an owned event-first binding (%s)", async outcome => {
  const runId = "binding-" + outcome;
  const tab = { ...pending, launchId: runId };
  const result = Promise.withResolvers<boolean>();
  const refreshSessions = vi.spyOn(useChatStore.getState(), "refreshSessions").mockResolvedValue(undefined);
  vi.mocked(ipc.bindSessionProviderIfAbsent).mockClear().mockReturnValueOnce(result.promise);
  useChatStore.setState({
    active: tab, openTabs: [tab],
    bySession: { [pendingKey]: {
      ...EMPTY_SESSION, activeRunId: runId, pendingRunId: runId, streaming: true,
      activeProvider: "custom", requestedModel: "",
    } },
  });
  routeRun(runId, pendingKey);
  try {
    announce(runId, 1);
    expect(ipc.bindSessionProviderIfAbsent).toHaveBeenCalledExactlyOnceWith("grok", "first", "custom", "");
    expect(confirmedBinding(nativeKey, "custom")).toBe(false);
    if (outcome === "closed") useChatStore.setState({ active: null, openTabs: [] });
    if (outcome === "switched") useChatStore.setState(s => ({
      bySession: { ...s.bySession, [nativeKey]: { ...s.bySession[nativeKey], activeProvider: "other" } },
    }));
    if (outcome === "archived") useChatStore.setState({ archivedSessionKeys: { [nativeKey]: true } });
    if (outcome === "listed") useChatStore.setState({ sessions: [{
      ...optimisticMeta(native.engine, native.sessionId, WS, "Listed"), provider: "custom",
    }] });
    if (outcome === "failure") result.reject(Error("binding unavailable"));
    else result.resolve(outcome !== "conflict");
    await Promise.resolve();
    expect(confirmedBinding(nativeKey, "custom")).toBe(outcome === "inserted");
    if (outcome === "failure") {
      await vi.waitFor(() => expect(useChatStore.getState().actionError).toBe("binding unavailable"));
    }
    expect(refreshSessions).toHaveBeenCalledTimes(outcome === "conflict" ? 1 : 0);
  } finally {
    result.resolve(false);
    refreshSessions.mockRestore();
  }
});

it.each([false, true])("releases a stopped launch at tab close unless it still owns input (draft %s)", hasDraft => {
  const owner = "stopped-at-close";
  const detached = `launch:${owner}:${pendingKey}`;
  useChatStore.setState({
    bySession: { [pendingKey]: {
      ...EMPTY_SESSION, pendingRunId: owner, interrupted: true, settledRunIds: [owner],
      messages: [{ role: "user", seq: 1, ts: null, text: "stopped" }],
    } },
    drafts: hasDraft ? { [pendingKey]: "unsent" } : {},
  });
  useChatStore.getState().closeTab(pending.engine, null, WS);
  const state = useChatStore.getState();
  expect(state.bySession[pendingKey]).toBeUndefined();
  expect(state.drafts[pendingKey]).toBeUndefined();
  if (hasDraft) {
    expect(state.drafts[detached]).toBe("unsent");
    expect(state.bySession[detached]?.messages.map(m => m.text)).toEqual(["stopped"]);
  } else {
    expect(state.bySession[detached]).toBeUndefined();
  }
});

it("keeps detached input, aliases and outstanding receipts until their owner can be released", () => {
  const owner = "detached-request";
  const alias = "detached-receipt";
  const key = `launch:${owner}:${pendingKey}`;
  const session = {
    ...EMPTY_SESSION, pendingRunId: owner, interrupted: true, settledRunIds: [alias],
    messages: [{ role: "user", seq: 1, ts: null, text: "retry me", images: ["retry.png"] }],
  };
  const state = { ...useChatStore.getState(), bySession: { [key]: session, [pendingKey]: EMPTY_SESSION } };
  expect(releaseDetachedLaunch(state, pendingKey, owner)).toEqual({});
  expect(releaseDetachedLaunch(state, key, "unrelated")).toEqual({});
  const acknowledged = trackUnackedSend(pendingKey, owner);
  try {
    expect(releaseDetachedLaunch(state, key, alias)).toEqual({});
  } finally {
    acknowledged();
  }
  routeRun(alias, key);
  expect(releaseDetachedLaunch(state, key, owner)).toEqual({});
  runRouting.delete(alias);
  untrackRun(alias);
  routeRun(alias, nativeKey);
  try {
    expect(releaseDetachedLaunch(state, key, owner)).toEqual({});
  } finally {
    runRouting.delete(alias);
    untrackRun(alias);
  }
  for (const keep of [
    { error: "retryable" }, { activeRunId: alias }, { deliveryUncertain: true },
    { queue: [{ id: "q", text: "unsent", queuedAt: 1, images: [] }] },
  ]) {
    expect(releaseDetachedLaunch({ ...state, bySession: { [key]: { ...session, ...keep } } }, key, alias)).toEqual({});
  }
  expect(releaseDetachedLaunch({ ...state, drafts: { [key]: "draft" } }, key, owner)).toEqual({});
  expect(releaseDetachedLaunch({ ...state, composerAttachments: {
    [key]: { ...EMPTY_ATTACHMENTS, images: ["draft.png"] },
  } }, key, owner)).toEqual({});
  expect(releaseDetachedLaunch(state, key, alias).bySession).toEqual({ [pendingKey]: EMPTY_SESSION });
  expect(state.bySession[key]).toBe(session);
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

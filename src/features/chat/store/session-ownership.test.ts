import { WS, engineDeps, resetStore } from "../chat-store-test-fixture";
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { sha256Hex } from "@/lib/sha256";
import { clearSelectedBot, freezeSelectedBotBlock, getSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { startPluginChatRun } from "@/features/plugins/runtime/session-run-bridge";
import { getAutoCompactSettings, setAutoCompactThreshold } from "../auto-compact-context";
import { sessionKey, useChatStore } from "../store";
import { EMPTY_ATTACHMENTS, NO_ATTACHMENT_MOVES } from "./attachments";
import { handleEngineEvents } from "./engine-events";
import { watchDraft, watchTab } from "./ownership";
import { sessionContributionScope } from "./session-contributions";
import { EMPTY_SESSION, routeRun, runRouting } from "./stream";

const pending = { engine: "grok", sessionId: null, workspacePath: WS, provider: "custom", effort: "high" } as const;
const native = { engine: "grok", sessionId: "first", workspacePath: WS };
const pendingKey = sessionKey("grok", null, WS);
const nativeKey = sessionKey("grok", "first", WS);
const scope = sessionContributionScope("grok", null, WS);
const bot = { id: "draft-bot", name: "草稿助手", avatar: { type: "emoji", value: "🍊" } } as const;
const store = useChatStore.getState;

function sessionEvent(engine: string, sessionId: string, runId: string, seq: number) {
  handleEngineEvents([{ engine, sessionId, runId, seq, kind: "session", data: sessionId }], engineDeps());
}

function finish(engine: string, sessionId: string, runId: string) {
  handleEngineEvents([{ engine, sessionId, runId, seq: 9, kind: "done", data: { usage: null } }], engineDeps());
}

function announce(runId: string, seq: number) {
  sessionEvent(native.engine, native.sessionId, runId, seq);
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
  clearSelectedBot(WS, null, "grok");
  clearSelectedBot(WS, "first");
  for (const runId of runRouting.keys()) finish(native.engine, native.sessionId, runId);
});

const editBlock = "instructions for the unsent edit";

async function openSummaryEdit(engine: string) {
  const source = { engine, sessionId: "source-A", workspacePath: WS };
  const key = sessionKey(engine, null, WS);
  const text = "A 的第二问 🧭";
  const images = ["a.png", "b.png"];
  useChatStore.setState({
    activeEngine: engine, active: source, openTabs: [source],
    bySession: {
      [sessionKey(engine, source.sessionId, WS)]: { ...EMPTY_SESSION, messages: [
        { role: "user", seq: 1, text: "first question", ts: null },
        { role: "assistant", seq: 2, text: "answer for A", ts: null },
        { role: "user", seq: 3, text, ts: null },
      ] },
    },
  });
  selectSelectedBot(WS, source.sessionId, bot, engine);
  freezeSelectedBotBlock(WS, source.sessionId, editBlock, engine);
  onTestFinished(() => {
    clearSelectedBot(WS, source.sessionId, engine);
    clearSelectedBot(WS, null, engine);
    clearSelectedBot(WS, "session-B", engine);
  });
  vi.mocked(ipc.previewTurnFiles).mockResolvedValue({
    available: true, files: [], conflicts: [], incomplete: false, otherRunning: false,
  });
  if (engine === "claude") vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce("rewind_native_unavailable");
  await store().requestRevert({
    ...source, mode: "edit", text, images, forkAnchor: null,
    turnAnchor: { seqHint: 3, userTextSha256: sha256Hex(text), tailOccurrence: 0 },
  });
  expect(await store().confirmPendingRevert()).toBe(key);
  const edit = store();
  const selected = getSelectedBot(WS, null, engine);
  expect(selected?.block).toBe(editBlock);
  expect(edit.bySession[key].continuation).toContain("answer for A");
  expect(edit.composerAttachments[key].images).toEqual(images);
  const editScope = sessionContributionScope(engine, null, WS);
  const contributions = { remembered: {}, resets: {}, overflowed: true };
  useChatStore.setState({ sessionContributions: { [editScope]: contributions } });
  setAutoCompactThreshold(key, 39);
  return () => {
    const current = store();
    expect(current.openTabs.find(tab => tab.sessionId === null)).toBe(edit.active);
    expect(current.bySession[key]).toBe(edit.bySession[key]);
    expect(current.drafts[key]).toBe(text);
    expect(current.composerAttachments[key]).toBe(edit.composerAttachments[key]);
    expect(current.composerAttachments[key].images).toBe(edit.composerAttachments[key].images);
    expect(getSelectedBot(WS, null, engine)).toBe(selected);
    expect(getSelectedBot(WS, "session-B", engine)).toBeNull();
    expect(current.sessionContributions[editScope]).toBe(contributions);
    expect(getAutoCompactSettings(key).threshold).toBe(39);
    expect(getAutoCompactSettings(sessionKey(engine, "session-B", WS)).threshold).toBe(80);
  };
}

it.each(["claude", "omp"])("keeps A's unsent summary edit out of B's next %s prompt", async engine => {
  const checkEdit = await openSummaryEdit(engine);
  const id = "session-B";
  const key = sessionKey(engine, id, WS);
  await store().selectSession(engine, id, WS);
  checkEdit();
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
    if (engine === "claude") sessionEvent(engine, id, runId!, 1);
    return { runId: runId!, sessionId: id };
  });
  expect(await store().send("first B", [])).toBe(true);
  const first = vi.mocked(ipc.sendMessage).mock.calls[0][0];
  expect(first).toMatchObject({ sessionId: id, prompt: "first B" });
  const runId = engine === "omp" ? "observed-omp" : first.runId!;
  if (engine === "omp") {
    finish(engine, id, first.runId!);
    expect(runRouting.has(runId)).toBe(false);
    sessionEvent(engine, id, runId, 1);
    expect(store().bySession[key].observedTurn).toBeDefined();
  }
  sessionEvent(engine, id, runId, 2);
  expect(runRouting.get(runId)).toBe(key);
  checkEdit();
  finish(engine, id, runId);

  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({ runId: runId!, sessionId: id }));
  expect(await store().send("second B", [])).toBe(true);
  expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
  const second = vi.mocked(ipc.sendMessage).mock.calls[1][0];
  expect(second).toMatchObject({ sessionId: id, prompt: "second B", imagePaths: null });
  expect(second.prompt).not.toContain(editBlock);
  expect(second.promptContributions.map(part => part.content).join(" ")).not.toContain("answer for A");
  finish(engine, id, second.runId!);
  checkEdit();
});

function contributeForSession() {
  const dispose = registerTurnHooks("test.ownership", {
    beforeTurn: () => ({ promptContributions: [{
      id: "session-note", content: "remember this run", placement: "system-tail",
      visibility: "internal", persistence: "session",
    }] }),
  });
  onTestFinished(dispose);
}

it.each(["before", "after"])("adopts the owner once with a session event %s the receipt, then protects the reopened key", async when => {
  contributeForSession();
  selectSelectedBot(WS, null, bot, pending.engine);
  freezeSelectedBotBlock(WS, null, "owner instructions", pending.engine);
  setAutoCompactThreshold(pendingKey, 62);
  const attachments = { ...EMPTY_ATTACHMENTS, images: ["next.png"] };
  const tab = watchTab(pendingKey);
  onTestFinished(tab.release);
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
    store().setDraft(pendingKey, "next input");
    store().setComposerAttachments(pendingKey, attachments);
    if (when === "before") announce(runId!, 1);
    return { runId: runId!, sessionId: native.sessionId };
  });
  expect(await store().send("initial send", [])).toBe(true);
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  expect(runRouting.get(runId)).toBe(nativeKey);
  expect(tab.isCurrent()).toBe(false);
  expect(store().active?.sessionId).toBe(native.sessionId);
  expect(store().drafts[nativeKey]).toBe("next input");
  expect(store().composerAttachments[nativeKey]).toBe(attachments);
  expect(getSelectedBot(WS, native.sessionId)?.block).toBe("owner instructions");
  expect(getSelectedBot(WS, null, pending.engine)).toBeNull();
  expect(getAutoCompactSettings(nativeKey).threshold).toBe(62);
  expect(store().sessionContributions[scope]).toBeUndefined();
  const remembered = store().sessionContributions[nativeKey].remembered;
  expect(Object.values(remembered).map(part => part.content)).toEqual(["remember this run"]);

  store().startNewChat(WS, pending.engine);
  store().setDraft(pendingKey, "replacement input");
  const closed = watchDraft(pendingKey);
  onTestFinished(closed.release);
  store().closeTab(pending.engine, null, WS);
  store().startNewChat(WS, pending.engine);
  expect(closed.isCurrent()).toBe(false);
  const reopened = store().active;
  const replacement = { ...EMPTY_ATTACHMENTS, images: ["replacement.png"] };
  store().setComposerAttachments(pendingKey, replacement);
  selectSelectedBot(WS, null, { ...bot, id: "replacement" }, pending.engine);
  setAutoCompactThreshold(pendingKey, 41);
  const draft = watchDraft(pendingKey);
  onTestFinished(draft.release);
  announce(runId, 2);
  expect(store().active).toBe(reopened);
  expect(draft.isCurrent()).toBe(true);
  expect(store().drafts[pendingKey]).toBe("replacement input");
  expect(store().composerAttachments[pendingKey]).toBe(replacement);
  expect(getSelectedBot(WS, null, pending.engine)?.id).toBe("replacement");
  expect(getAutoCompactSettings(pendingKey).threshold).toBe(41);
  expect(store().sessionContributions[nativeKey].remembered).toBe(remembered);
});

it.each(["before", "after"])("moves only the isolated plugin contribution on an event %s the receipt", async when => {
  const checkEdit = await openSummaryEdit("omp");
  contributeForSession();
  const id = "session-B";
  let isolatedRoute: string | undefined;
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
    isolatedRoute = runRouting.get(runId!);
    if (when === "before") sessionEvent("omp", id, runId!, 1);
    return { runId: runId!, sessionId: null };
  });
  const { runId } = await startPluginChatRun("test.ownership", {
    engine: "omp", workspacePath: WS, prompt: "plugin task", model: "plugin-model",
  });
  expect(isolatedRoute).toMatch(/^run:/);
  if (when === "after") sessionEvent("omp", id, runId, 1);
  sessionEvent("omp", id, runId, 2);
  const key = sessionKey("omp", id, WS);
  expect(runRouting.get(runId)).toBe(key);
  expect(store().bySession[isolatedRoute!]).toBeUndefined();
  expect(store().bySession[key].messages.map(row => row.text)).toEqual(["plugin task"]);
  const scopes = store().sessionContributions;
  expect(Object.keys(scopes).sort()).toEqual([key, sessionContributionScope("omp", null, WS)].sort());
  expect(Object.values(scopes[key].remembered).map(part => part.content)).toEqual(["remember this run"]);
  expect(vi.mocked(ipc.sendMessage).mock.calls[0][0].prompt).toBe("plugin task");
  checkEdit();
  finish("omp", id, runId);
});

it("moves the routed native transcript to an updated id without adopting the pending tab", () => {
  const runId = "native-update";
  const nextKey = sessionKey("grok", "updated", WS);
  const images = { ...EMPTY_ATTACHMENTS, images: ["native.png"] };
  useChatStore.setState({
    openTabs: [pending, native],
    bySession: { [nativeKey]: { ...EMPTY_SESSION, messages: [{ seq: 1, role: "user", text: "native input", ts: null }] } },
    drafts: { [pendingKey]: "pending", [nativeKey]: "native" },
    composerAttachments: { [nativeKey]: images },
  });
  routeRun(runId, nativeKey);
  sessionEvent("grok", "updated", runId, 1);
  expect(runRouting.get(runId)).toBe(nextKey);
  expect(store().bySession[nextKey].messages[0].text).toBe("native input");
  expect(store().bySession[nativeKey]).toBeUndefined();
  expect(store().drafts).toEqual({ [pendingKey]: "pending", [nextKey]: "native" });
  expect(store().composerAttachments[nextKey]).toBe(images);
  expect(store().active).toBe(pending);
  finish("grok", "updated", runId);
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
  selectSelectedBot(WS, null, bot, pending.engine);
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
  expect(getSelectedBot(WS, null, pending.engine)).toBeNull();
  expect(getAutoCompactSettings(nativeKey).threshold).toBe(61);
  setAutoCompactThreshold(pendingKey, 48);
  announce(runId, 2);
  expect(getAutoCompactSettings(pendingKey).threshold).toBe(48);
  expect(getAutoCompactSettings(nativeKey).threshold).toBe(61);
});

it("does not persist another turn's selection after its acknowledgement won the race", async () => {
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
  for (const save of [ipc.rememberSessionModel, ipc.rememberSessionProvider, ipc.rememberSessionEffort]) {
    expect(save).toHaveBeenCalledWith("grok", "first", expect.any(String));
    vi.mocked(save).mockClear();
  }
  useChatStore.setState({ models: {}, efforts: {}, providers: {} });
  useChatStore.getState().startNewChat(WS, "grok");
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
    handleEngineEvents([{
      runId: runId!, engine: "grok", sessionId: "second", seq: 1, kind: "session", data: "second",
    }], engineDeps());
    return { runId: runId!, sessionId: "second" };
  });
  await useChatStore.getState().send("second", []);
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

import { resetStore, WS } from "./chat-store-test-fixture";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { clearSelectedBot, getSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { listenEngineEvents } from "@/lib/events";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { useComposerActions } from "./components/use-composer-actions";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION, runRouting } from "./store/stream";

vi.mock("@/lib/platform", async original => ({
  ...(await original<typeof import("@/lib/platform")>()),
  isWeb: false,
}));

const { getState: get, setState: set } = useChatStore;
const send = vi.mocked(ipc.sendMessage);
const stop = vi.mocked(ipc.interruptSession);
const tick = () => new Promise<void>(resolve => setTimeout(resolve, 0));
const deferredSend = () => Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
let emit: Parameters<typeof listenEngineEvents>[0];

beforeAll(async () => {
  await get().init();
  emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
});

beforeEach(() => {
  vi.clearAllMocks();
  resetStore();
  send.mockReset().mockImplementation(async request => ({
    runId: request.runId!, sessionId: request.sessionId,
  }));
  stop.mockReset().mockResolvedValue(true);
  set({ permission: "auto", composerAttachments: {}, sessions: [], actionError: null });
});

function open(engine = "codex", sessionId: string | null = "review") {
  const tab = { engine, sessionId, workspacePath: WS };
  const key = sessionKey(engine, sessionId, WS);
  set({
    engines: [{
      id: engine, available: true, enabled: true, supportsImages: true,
      supportsComputerUse: true, permissions: ["auto", "manual", "bypass"],
    }],
    active: tab, openTabs: [tab], activeEngine: engine,
    bySession: { [key]: { ...EMPTY_SESSION } },
  });
  return { tab, key, current: () => get().bySession[key] };
}

async function submitted(n = 1) {
  await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(n));
  return send.mock.calls[n - 1][0];
}

async function submitDraft(key: string) {
  const { active, drafts, composerAttachments } = get();
  const images = composerAttachments[key]?.images ?? [];
  let submit!: ReturnType<typeof useComposerActions>["submit"];
  function Composer() {
    submit = useComposerActions({
      active, sessionKey: key, streaming: false, images,
      clearImages: () => get().setComposerAttachments(key, null),
      importImageFiles: vi.fn(), supportsImages: true, composerInputRef: { current: null },
    }).submit;
    return null;
  }
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const root = createRoot(document.createElement("div"));
  try {
    await act(async () => root.render(createElement(Composer)));
    await act(async () => submit(drafts[key]));
    await tick();
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
}

describe("queued input ownership and retry", () => {
  it("rejects edits from a different workspace and drains the original image in the background", async () => {
    const { tab, key, current } = open();
    await get().selectSession(tab.engine, tab.sessionId!, WS);
    await get().send("X", []);
    const { runId } = await submitted();
    get().queueMessage("A", ["a.png"]);
    const [a] = current().queue;
    const other = { ...tab, workspacePath: "/tmp/other" };
    set({ active: other, openTabs: [tab, other] });
    get().editQueued(a.id, "wrong workspace", key, undefined, other);
    expect.soft(current().queue[0]).toEqual(a);
    emit([{ ...tab, runId: runId!, seq: 1, kind: "done", data: { usage: null } }]);
    get().finishQueuedEdit(a.id, true, key, other);
    expect(await submitted(2)).toMatchObject({ ...tab, prompt: "A", imagePaths: ["a.png"] });
    expect(get().active).toEqual(other);
    expect(current().queue).toEqual([]);
  });

  it.each(["save", "remove", "clear", "send"] as const)(
    "does not let a different workspace %s the original queued input", async operation => {
      const { tab, key, current } = open();
      const other = { ...tab, workspacePath: "/tmp/other" };
      get().queueMessage("A", ["a.png"]);
      const id = current().queue[0].id;
      if (operation === "save") get().editQueued(id, "A2", key, undefined, tab);
      get().closeTab(tab.engine, tab.sessionId, WS);
      await get().selectSession(tab.engine, tab.sessionId!, WS);
      set({ active: other, openTabs: [tab, other] });
      const [before] = current().queue;
      expect(before).toMatchObject({ id, text: "A", images: ["a.png"], manualOnly: true });
      if (operation === "save") get().finishQueuedEdit(id, true, key, other);
      if (operation === "remove") get().removeQueued(id, key, other);
      if (operation === "clear") get().clearQueue(key, other);
      if (operation === "send") await get().sendQueuedNow(id, key, other);
      await tick();
      expect.soft(send).not.toHaveBeenCalled();
      expect(current().queue).toEqual([before]);
    },
  );

  it("requires the original workspace to restore and retry a failed image", async () => {
    const { tab, key, current } = open();
    const other = { ...tab, workspacePath: "/tmp/other" };
    get().queueMessage("A", ["a.png"]);
    const [a] = current().queue;
    send.mockRejectedValueOnce(Error("spawn failed"));
    await get().sendQueuedNow(a.id, key, tab);
    expect(current().failedQueue).toMatchObject([{ id: a.id, text: "A", images: ["a.png"] }]);
    set({ active: other, openTabs: [tab, other] });
    get().resolveFailedQueueItem(key, a.id, true, other);
    expect.soft(current().failedQueue).toHaveLength(1);
    expect.soft(current().queue).toEqual([]);
    get().resolveFailedQueueItem(key, a.id, true, tab);
    await get().sendQueuedNow(a.id, key, tab);
    expect(await submitted(2)).toMatchObject({ ...tab, prompt: "A", imagePaths: ["a.png"] });
    expect(current().failedQueue).toEqual([]);
  });

  it("prevents another workspace from claiming a recovered draft with the same session id", async () => {
    const { tab, key } = open();
    const other = { ...tab, workspacePath: "/tmp/other" };
    send.mockRejectedValueOnce(Error("CCGUI_CODEX_HISTORY_RECOVERY_FAILED"));
    await get().send("A2", ["a.png"]);
    expect(get().drafts[key]).toBe("A2");
    set({ active: other, openTabs: [tab, other] });
    await submitDraft(key);
    expect(send).toHaveBeenCalledTimes(1);
    expect(get().drafts[key]).toBe("A2");
    expect(get().composerAttachments[key].images).toEqual(["a.png"]);
    get().closeTab(other.engine, other.sessionId, other.workspacePath);
    await get().selectSession(tab.engine, tab.sessionId!, WS);
    expect(get().active).toMatchObject(tab);
    await submitDraft(key);
    expect(await submitted(2)).toMatchObject({ ...tab, prompt: "A2", imagePaths: ["a.png"] });
  });

  it("keeps queued and recovered images with their owner when selecting the same native id in another workspace", async () => {
    const { tab, key, current } = open();
    const sessionId = tab.sessionId!;
    const other = { ...tab, workspacePath: "/tmp/other" };
    const source = { engine: tab.engine, workspacePath: WS };
    set({
      active: null, openTabs: [],
      sessions: [tab, other].map(entry => ({
        ...entry, sessionId, filePath: entry.workspacePath + "/review.jsonl",
        fileSize: 0, fileMtimeMs: 0, createdAt: 1, updatedAt: 1,
        messageCount: 0, title: "", preview: "", pinned: false, customTitle: null,
      })),
    });
    async function selectPeer() {
      set({ actionError: null });
      await get().selectSession(other.engine, sessionId, other.workspacePath);
      expect(get().actionError).toBe(i18n.t("chat.sessionUnsentSourceChanged"));
      expect(get().active).toMatchObject(tab);
      expect(current().historySource).toMatchObject({ workspacePath: WS });
    }
    async function returnToOwner() {
      get().startNewChat(other.workspacePath, other.engine);
      expect(get().active).toMatchObject({ ...other, sessionId: null });
      await get().selectSession(tab.engine, sessionId, WS);
      expect(get().active).toMatchObject(tab);
    }

    await get().selectSession(tab.engine, sessionId, WS);
    expect(get().active).toMatchObject(tab);
    get().queueMessage("A", ["a.png"]);
    const [a] = current().queue;
    expect(a).toMatchObject({ text: "A", images: ["a.png"], source });
    await selectPeer();
    get().editQueued(a.id, "wrong workspace", key, undefined, other);
    get().finishQueuedEdit(a.id, true, key, other);
    get().removeQueued(a.id, key, other);
    await get().sendQueuedNow(a.id, key, other);
    expect(send).not.toHaveBeenCalled();
    expect(current().queue).toEqual([a]);

    await returnToOwner();
    get().editQueued(a.id, "A2", key, undefined, tab);
    get().finishQueuedEdit(a.id, true, key, tab);
    send.mockRejectedValueOnce(Error("CCGUI_CODEX_HISTORY_RECOVERY_FAILED"));
    await get().sendQueuedNow(a.id, key, tab);
    const request = { ...tab, prompt: "A2", imagePaths: ["a.png"] };
    expect(await submitted()).toMatchObject(request);
    await selectPeer();
    expect(current().recoveredInput).toMatchObject({ text: "A2", images: ["a.png"], source });
    expect(get().drafts[key]).toBe("A2");
    expect(get().composerAttachments[key].images).toEqual(["a.png"]);

    await returnToOwner();
    await submitDraft(key);
    expect(await submitted(2)).toMatchObject(request);
    expect(current().queue).toEqual([]);
  });

  it.each([
    ["CCGUI_CODEX_PROVIDER_CHECK_FAILED", false],
    ["CCGUI_CODEX_PROVIDER_MISSING:custom", false],
    ['CCGUI_CODEX_PROVIDER_CONFLICT:{"requiredProvider":"custom","providerId":"channel-12","modelProvider":"relay"}', true],
    ['CCGUI_CODEX_PROVIDER_CONFLICT:{"requiredProvider":"custom","providerId":"channel-12","modelProvider":"relay"}', false],
  ] as const)("retries edited text and images before B after %s (dismissed: %s)", async (error, dismiss) => {
    const { tab, key, current } = open();
    get().queueMessage("A", ["a.png"]);
    const id = current().queue[0].id;
    get().editQueued(id, "A2", key);
    get().finishQueuedEdit(id, true, key);
    await get().sendQueuedNow(id, key);
    const first = await submitted();
    expect(first).toMatchObject({ ...tab, prompt: "A2", imagePaths: ["a.png"] });
    get().queueMessage("B", []);
    emit([{ ...tab, runId: first.runId!, seq: 1, kind: "error", data: error }]);
    if (dismiss) get().dismissSessionError(key);
    expect(get().drafts[key]).toBe("A2");
    expect(get().composerAttachments[key].images).toEqual(["a.png"]);
    await submitDraft(key);
    expect.soft(await submitted(2)).toMatchObject({ ...tab, prompt: "A2", imagePaths: ["a.png"] });
    expect(current().queue.map(item => item.text)).toEqual(["B"]);
    expect(current().streaming).toBe(true);
  });

  it.each(["ordinary", "converted", "computer use"] as const)(
    "preserves the saved task type on composer retry (%s)", async kind => {
      const { tab, key, current } = open();
      const computerUse = kind === "computer use";
      const text = computerUse ? "打开计算器" : "/ccgui-cua 打开计算器";
      get().queueMessage("A", [], { computerUse: kind !== "ordinary" });
      const [a] = current().queue;
      get().editQueued(a.id, text, key, kind === "converted");
      get().finishQueuedEdit(a.id, true, key);
      send.mockRejectedValueOnce(Error("CCGUI_CODEX_HISTORY_RECOVERY_FAILED"));
      await get().sendQueuedNow(a.id, key);
      expect(await submitted()).toMatchObject({ ...tab, prompt: text, computerUse });
      expect(get().drafts[key]).toBe(text);
      vi.mocked(ipc.computerUseSetActive).mockClear();
      await submitDraft(key);
      expect.soft(await submitted(2)).toMatchObject({ ...tab, prompt: text, computerUse });
      if (computerUse) expect(ipc.computerUseSetActive).toHaveBeenCalledWith(true);
      else expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
      expect(current().queue).toEqual([]);
    },
  );
});

const assistant = (id: string) => ({
  id, name: id, icon: "🤖", prompt: "instructions for " + id, promptHash: "hash-" + id,
});

function pickAssistant(sessionId: string | null, id = "first") {
  selectSelectedBot(WS, sessionId, {
    id, name: id, source: "builtIn", avatar: { type: "emoji", value: "🤖" },
  });
}

function holdFirstHook() {
  const gate = Promise.withResolvers<void>();
  const beforeTurn = vi.fn<() => Promise<void>>().mockResolvedValue(undefined).mockReturnValueOnce(gate.promise);
  const dispose = registerTurnHooks("test.review-queue", { beforeTurn });
  return { gate, beforeTurn, dispose };
}

describe("sending while resolving an assistant or waiting for plugins", () => {
  beforeEach(() => {
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReset().mockImplementation(async id => assistant(id));
  });

  afterEach(() => {
    for (const id of ["review", "adopted", null]) clearSelectedBot(WS, id);
  });

  it.each(["done", "adopted"] as const)("releases the assistant lookup before the launch reply after %s", async action => {
    const { tab, key } = open("codex", action === "adopted" ? null : "review");
    pickAssistant(tab.sessionId);
    const launch = deferredSend();
    send.mockReturnValueOnce(launch.promise);
    const sending = get().send("X", []);
    const runId = (await submitted()).runId!;
    const sessionId = tab.sessionId ?? "adopted";
    if (action === "done") {
      emit([{ ...tab, runId, seq: 1, kind: "done", data: { usage: null } }]);
      expect(get().bySession[key].streaming).toBe(false);
    } else {
      emit([{ ...tab, runId, sessionId, seq: 1, kind: "session", data: sessionId }]);
      expect(get().active?.sessionId).toBe(sessionId);
      get().startNewChat(WS, tab.engine);
      expect(get().active).toMatchObject(tab);
    }
    const later = get().send("B", ["b.png"]);
    const expected = { ...tab, prompt: expect.stringMatching(/^B(?:\n|$)/), imagePaths: ["b.png"] };
    try {
      expect(await submitted(2)).toMatchObject(expected);
    } finally {
      launch.resolve({ runId, sessionId });
      await Promise.all([sending, later]);
    }
    await tick();
    expect(send).toHaveBeenCalledTimes(2);
    const second = send.mock.calls[1][0];
    expect(second).toMatchObject(expected);
    expect(runRouting.get(second.runId!)).toBe(key);
    expect(get().bySession[key]).toMatchObject({ streaming: true, queue: [] });
    expect(runRouting.get(runId)).toBe(action === "done" ? undefined : "codex/adopted");
  });

  it("allows B with its image immediately after stopping the first assistant during beforeTurn", async () => {
    const { tab, key, current } = open();
    pickAssistant(tab.sessionId);
    const { gate, beforeTurn, dispose } = holdFirstHook();
    try {
      const first = get().send("X", []);
      await vi.waitFor(() => expect(beforeTurn).toHaveBeenCalledOnce());
      await get().interrupt(tab);
      const later = get().send("B", ["b.png"]);
      const expected = { ...tab, prompt: expect.stringMatching(/^B(?:\n|$)/), imagePaths: ["b.png"] };
      try {
        expect(await submitted()).toMatchObject(expected);
      } finally {
        gate.resolve();
        await Promise.all([first, later]);
      }
      await tick();
      expect(send).toHaveBeenCalledTimes(1);
      const second = send.mock.calls[0][0];
      expect(second).toMatchObject(expected);
      expect(runRouting.get(second.runId!)).toBe(key);
      expect(current().queue.map(item => item.text)).not.toContain("B");
      expect(current().streaming).toBe(true);
      expect(stop).not.toHaveBeenCalled();
    } finally {
      gate.resolve();
      dispose();
    }
  });

  it("keeps a queued command behind the first assistant lookup even after Send Now", async () => {
    const { tab, key, current } = open();
    pickAssistant(tab.sessionId);
    const preset = Promise.withResolvers<ReturnType<typeof assistant>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(preset.promise);
    const first = get().send("X", []);
    await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce());
    get().queueMessage("/review", []);
    const selected = get().sendQueuedNow(current().queue[0].id, key);
    await tick();
    expect.soft(send).not.toHaveBeenCalled();
    preset.resolve(assistant("first"));
    await Promise.all([first, selected]);
    await tick();
    expect.soft(send.mock.calls.map(([request]) => request.prompt.split("\n")[0])).toEqual(["X"]);
    const active = [...runRouting].filter(([, owner]) => owner === key);
    expect(active).toHaveLength(1);
    expect(current().queue).toMatchObject([{ text: "/review" }]);
    emit([{ ...tab, runId: active[0][0], seq: 1, kind: "done", data: { usage: null } }]);
    expect(await submitted(2)).toMatchObject({ ...tab, prompt: "/review" });
    expect(current().queue).toEqual([]);
  });

  it.each(["resolve", "reject"] as const)("ignores a removed item's late preset result after choosing another assistant (%s)", async result => {
    const { tab, key, current } = open();
    pickAssistant(tab.sessionId);
    const preset = Promise.withResolvers<ReturnType<typeof assistant>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(preset.promise);
    get().queueMessage("A", ["a.png"]);
    const [a] = current().queue;
    get().editQueued(a.id, "A2", key);
    get().finishQueuedEdit(a.id, true, key);
    const first = get().sendQueuedNow(a.id, key);
    await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledWith("first"));
    get().removeQueued(a.id, key);
    pickAssistant(tab.sessionId, "second");
    if (result === "resolve") preset.resolve(assistant("first"));
    else preset.reject(Error("removed assistant"));
    await first;
    expect.soft(getSelectedBot(WS, tab.sessionId)?.id).toBe("second");
    expect.soft(getSelectedBot(WS, tab.sessionId)?.block).toBeUndefined();
    expect(send).not.toHaveBeenCalled();
    await get().send("B", ["b.png"]);
    const request = await submitted();
    expect.soft(request.prompt).not.toContain(assistant("first").prompt);
    expect(request).toMatchObject({
      ...tab, prompt: expect.stringContaining(assistant("second").prompt), imagePaths: ["b.png"],
    });
    expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenLastCalledWith("second");
  });

  it.each(["stop", "stop with draft", "send B"] as const)("restores exactly one unsent A2 with its image when cancelled inside beforeTurn (%s)", async action => {
    const { tab, key, current } = open();
    get().queueMessage("A", ["a.png"]);
    const [a] = current().queue;
    get().editQueued(a.id, "A2", key);
    get().finishQueuedEdit(a.id, true, key);
    const { gate, beforeTurn, dispose } = holdFirstHook();
    try {
      const sending = get().sendQueuedNow(a.id, key);
      await vi.waitFor(() => expect(beforeTurn).toHaveBeenCalledOnce());
      expect(send).not.toHaveBeenCalled();
      if (action === "stop with draft") {
        get().setDraft(key, "new draft");
        get().setComposerAttachments(key, { images: ["new.png"], previews: {}, error: null });
      }
      if (action !== "send B") await get().interrupt(tab);
      else {
        get().queueMessage("B", ["b.png"]);
        const b = current().queue.find(item => item.text === "B")!;
        await get().sendQueuedNow(b.id, key);
      }
      gate.resolve();
      await sending;
      await tick();
      if (action !== "send B") {
        expect(send).not.toHaveBeenCalled();
        expect(current()).toMatchObject({ streaming: false, interrupted: true });
        if (action === "stop with draft") {
          expect(get().drafts[key]).toBe("new draft");
          expect(get().composerAttachments[key].images).toEqual(["new.png"]);
        }
      } else {
        expect(await submitted()).toMatchObject({ ...tab, prompt: "B", imagePaths: ["b.png"] });
        expect(current().streaming).toBe(true);
      }
      expect.soft(current().messages.filter(row => row.role === "user" && row.text === "A2")).toEqual([]);
      const recoverable = [
        ...current().queue, ...(current().failedQueue ?? []),
        { text: get().drafts[key], images: get().composerAttachments[key]?.images },
      ].filter(item => item.text === "A2");
      expect(recoverable).toMatchObject([{ images: ["a.png"] }]);
      expect(stop).not.toHaveBeenCalled();
    } finally {
      gate.resolve();
      dispose();
    }
  });

  it("commits a single user row when a failed edited image is restored and sent manually", async () => {
    const { tab, key, current } = open();
    get().queueMessage("A", ["a.png"]);
    const [a] = current().queue;
    get().editQueued(a.id, "A2", key);
    get().finishQueuedEdit(a.id, true, key);
    send.mockRejectedValueOnce(Error("spawn failed"));
    await get().sendQueuedNow(a.id, key);
    expect(current().failedQueue).toMatchObject([{ id: a.id, text: "A2", images: ["a.png"] }]);
    get().resolveFailedQueueItem(key, a.id, true);
    await get().sendQueuedNow(a.id, key);
    const retry = await submitted(2);
    expect(retry).toMatchObject({ ...tab, prompt: "A2", imagePaths: ["a.png"] });
    expect(runRouting.get(retry.runId!)).toBe(key);
    expect(current().messages.filter(row => row.role === "user")).toMatchObject([{ text: "A2", images: ["a.png"] }]);
  });
});

describe("queue pause state and background channels", () => {
  it.each(["remove", "clear"] as const)("dismisses the pause reason when the last paused row is gone (%s)", action => {
    const { key, current } = open();
    get().queueMessage("A", ["a.png"]);
    get().setPermission("manual");
    expect(current().error).toBe(i18n.t("chat.queuePaused"));
    if (action === "remove") get().removeQueued(current().queue[0].id, key);
    else get().clearQueue(key);
    expect(current().queue).toEqual([]);
    expect(current().error).toBeFalsy();
    expect(send).not.toHaveBeenCalled();
  });

  it.each([false, true])("rechecks the head after moving a paused message behind B (stopped: %s)", async stopped => {
    const { tab, key, current } = open();
    await get().send("X", []);
    const runId = (await submitted()).runId!;
    get().queueMessage("A", ["a.png"]);
    const [a] = current().queue;
    get().setPermission("manual");
    get().queueMessage("B", ["b.png"]);
    const b = current().queue[1];
    expect(current().queue[0].manualOnly).toBe(true);
    if (stopped) await get().interrupt(tab);
    else emit([{ ...tab, runId, seq: 1, kind: "done", data: { usage: null } }]);
    expect(send).toHaveBeenCalledTimes(1);
    get().moveQueued(a.id, "up", key);
    get().removeQueued(a.id, key);
    await tick();
    expect.soft(current().error).not.toBe(i18n.t("chat.queuePaused"));
    if (stopped) {
      expect(current()).toMatchObject({ interrupted: true, streaming: false, queue: [b] });
      expect(send).toHaveBeenCalledTimes(1);
      await get().sendQueuedNow(b.id, key);
    }
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({ ...tab, prompt: "B", imagePaths: ["b.png"], permission: "manual" });
    expect(current()).toMatchObject({ streaming: true, queue: [] });
  });

  it.each(["changed", "failed", "unchanged"] as const)(
    "uses the background provider write result before draining the old queue (%s)", async result => {
      const { tab, key, current } = open();
      await get().setProvider(tab.engine, "original");
      await get().send("X", []);
      const first = await submitted();
      expect(first.providerId).toBe("original");
      get().queueMessage("A", ["a.png"]);
      const [a] = current().queue;
      const gate = Promise.withResolvers<void>();
      vi.mocked(ipc.rememberSessionProvider).mockReturnValueOnce(gate.promise);
      const writing = get().setProvider(tab.engine, result === "unchanged" ? "original" : "different");
      await get().selectSession(tab.engine, "background", WS);
      expect(get().active?.sessionId).toBe("background");
      if (result === "failed") gate.reject(Error("provider write failed"));
      else gate.resolve();
      await writing;
      expect(current().activeProvider).toBe(result === "changed" ? "different" : "original");
      expect(get().bySession["codex/background"].activeProvider).not.toBe("different");
      await get().selectSession(tab.engine, tab.sessionId!, WS);
      await get().setProvider(tab.engine, "original");
      emit([{ ...tab, runId: first.runId!, seq: 1, kind: "done", data: { usage: null } }]);
      await tick();
      if (result === "changed") {
        expect.soft(send).toHaveBeenCalledTimes(1);
        expect(current().queue).toMatchObject([{ ...a, manualOnly: true }]);
        await get().sendQueuedNow(a.id, key);
      }
      expect(await submitted(2)).toMatchObject({ ...tab, providerId: "original", prompt: "A", imagePaths: ["a.png"] });
      expect(current().queue).toEqual([]);
    },
  );

  it("retains the original engine when the picker only targets the next new chat", async () => {
    const { tab, current } = open();
    set({ engines: [...get().engines, { ...get().engines[0], id: "claude" }] });
    await get().send("X", []);
    const runId = (await submitted()).runId!;
    get().queueMessage("A", ["a.png"]);
    get().setActiveEngine("claude");
    expect(get().activeEngine).toBe("claude");
    expect(get().active?.engine).toBe("codex");
    emit([{ ...tab, runId, seq: 1, kind: "done", data: { usage: null } }]);
    expect(await submitted(2)).toMatchObject({ ...tab, prompt: "A", imagePaths: ["a.png"] });
    expect(current().queue).toEqual([]);
  });
});

import { resetStore, WS } from "./chat-store-test-fixture";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { listenComputerUseEscape, listenEngineEvents } from "@/lib/events";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { appendAfterHistory, resequenceAfter } from "./store/message-order";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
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
let escape: Parameters<typeof listenComputerUseEscape>[0];

beforeAll(async () => {
  await get().init();
  emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
  escape = vi.mocked(listenComputerUseEscape).mock.calls.at(-1)![0];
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

describe("stopping a running task before sending an edited message", () => {
  it.each([
    ["stop", "same id"],
    ["stop", "without Esc"],
    ["send now", "same id"],
    ["send now", "legacy id before stop reply"],
    ["stop", "unconfirmed retry"],
  ] as const)("retries interruption using the launch acknowledgement during %s (%s)", async (action, timing) => {
    const { tab, key, current } = open("omp");
    const launch = deferredSend();
    send.mockReturnValueOnce(launch.promise);
    const sending = get().send("X", [], { computerUse: true });
    const runId = (await submitted()).runId!;
    expect(ipc.computerUseSetActive).toHaveBeenCalledWith(true);
    get().queueMessage("A", ["a.png"]);
    const early = Promise.withResolvers<boolean>();
    stop.mockReturnValueOnce(early.promise).mockResolvedValue(false);
    const stopping = action === "stop" ? get().interrupt(tab) : get().sendQueuedNow(current().queue[0].id, key);
    await vi.waitFor(() => expect(stop).toHaveBeenCalledWith(tab.sessionId));
    if (timing !== "without Esc") escape();
    const legacy = timing === "legacy id before stop reply";
    if (!legacy) early.resolve(false);
    await tick();
    expect.soft(runRouting.get(runId)).toBe(key);
    expect.soft(ipc.computerUseSetActive).not.toHaveBeenCalledWith(false);
    const earlyIds = [tab.sessionId];
    if (timing !== "without Esc") earlyIds.push(runId);
    if (!legacy) earlyIds.push(runId);
    expect(stop.mock.calls.map(([id]) => id)).toEqual(earlyIds);
    const actual = legacy ? "legacy-run" : runId;
    stop.mockClear().mockImplementation(async id => id === actual && timing !== "unconfirmed retry");
    launch.resolve({ runId: actual, sessionId: tab.sessionId });
    await tick();
    if (legacy) early.resolve(false);
    await Promise.all([stopping, sending]);
    await tick();
    expect.soft(stop).toHaveBeenCalledWith(actual);
    if (timing === "unconfirmed retry") {
      expect.soft(runRouting.get(actual)).toBe(key);
      expect.soft(current().streaming).toBe(true);
      expect.soft(ipc.computerUseSetActive).not.toHaveBeenCalledWith(false);
      stop.mockClear().mockResolvedValue(true);
      escape();
      await tick();
      expect.soft(stop).toHaveBeenCalledWith(actual);
    }
    expect.soft(runRouting.has(actual)).toBe(false);
    expect.soft(runRouting.has(runId)).toBe(false);
    expect.soft(current().streaming).toBe(false);
    expect.soft(get().streamingByKey[key]).toBeFalsy();
    expect.soft(ipc.computerUseSetActive).toHaveBeenLastCalledWith(false);
    expect(send).toHaveBeenCalledTimes(1);
    expect(current().queue).toMatchObject([{ text: "A", images: ["a.png"] }]);
  });

  it.each(["codex", "omp"])("cancels the pending %s computer-use replacement when Esc precedes the stop reply", async engine => {
    const { tab, key, current } = open(engine);
    await get().send("A", ["a.png"], { computerUse: true });
    const runId = (await submitted()).runId!;
    get().queueMessage("B", ["b.png"], { computerUse: true });
    const [b] = current().queue;
    const pending = Promise.withResolvers<boolean>();
    stop.mockReturnValueOnce(pending.promise);
    const replacing = get().sendQueuedNow(b.id, key);
    await vi.waitFor(() => expect(stop).toHaveBeenCalledWith(engine === "codex" ? runId : tab.sessionId));
    escape();
    await tick();
    expect(send).toHaveBeenCalledTimes(1);
    pending.resolve(true);
    await expect(replacing).resolves.toBe(false);
    await tick();
    expect(stop).toHaveBeenCalledWith(runId);
    expect(runRouting.has(runId)).toBe(false);
    expect(current()).toMatchObject({
      interrupted: true, streaming: false,
      queue: [{ id: b.id, text: "B", images: ["b.png"], computerUse: true }],
    });
    expect(ipc.computerUseSetActive).toHaveBeenLastCalledWith(false);
    expect(send).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      ...tab, prompt: "A", imagePaths: ["a.png"], computerUse: true,
    }));
    await get().sendQueuedNow(b.id, key);
    expect(await submitted(2)).toMatchObject({ ...tab, prompt: "B", imagePaths: ["b.png"], computerUse: true });
  });

  it.each([
    ["stop", true], ["stop", false], ["send now", true], ["send now", false],
  ] as const)("preserves an unconfirmed OpenCode stop (%s, session reply %s)", async (action, reply) => {
    const { tab, key, current } = open("opencode");
    await get().send("X", []);
    const runId = (await submitted()).runId!;
    get().queueMessage("A", ["a.png"]);
    const pending = Promise.withResolvers<boolean>();
    stop.mockReturnValueOnce(pending.promise).mockResolvedValue(false);
    const stopping = action === "stop" ? get().interrupt(tab) : get().sendQueuedNow(current().queue[0].id, key);
    await vi.waitFor(() => expect(stop).toHaveBeenCalledWith(tab.sessionId));
    emit([{ ...tab, runId, seq: 1, kind: "error", data: "CCGUI_OPENCODE_STOP_UNCONFIRMED" }]);
    pending.resolve(reply);
    await stopping;
    await tick();
    expect(stop.mock.calls).toEqual([[tab.sessionId], [runId]]);
    expect.soft(send).toHaveBeenCalledTimes(1);
    expect.soft(current().queue).toMatchObject([{ text: "A", images: ["a.png"] }]);
    expect(current()).toMatchObject({ deliveryUncertain: true, error: i18n.t("chat.opencodeStopUnconfirmed") });
  });

  it("retains the delivery warning and A when a Claude launch fails without a terminal event during stop", async () => {
    const { tab, key, current } = open("claude");
    const launch = deferredSend();
    send.mockReturnValueOnce(launch.promise);
    const sending = get().send("X", []);
    const runId = (await submitted()).runId!;
    get().queueMessage("A", ["a.png"]);
    const pending = Promise.withResolvers<boolean>();
    stop.mockReturnValueOnce(pending.promise).mockResolvedValue(false);
    const stopping = get().sendQueuedNow(current().queue[0].id, key);
    await vi.waitFor(() => expect(stop).toHaveBeenCalledWith(tab.sessionId));
    launch.reject(Error("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN"));
    await sending;
    pending.resolve(false);
    await stopping;
    await tick();
    expect(stop.mock.calls).toEqual([[tab.sessionId], [runId]]);
    expect.soft(send).toHaveBeenCalledTimes(1);
    expect.soft(current().queue).toMatchObject([{ text: "A", images: ["a.png"] }]);
    expect(current()).toMatchObject({ deliveryUncertain: true, error: i18n.t("chat.followupDeliveryUnknown") });
  });

  it("keeps the delivery warning when changing permissions pauses B", async () => {
    const { current } = open("claude");
    send.mockImplementationOnce(async () => {
      get().queueMessage("B", []);
      throw Error("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
    });
    await get().send("X", []);
    get().setPermission("manual");
    expect(current().queue).toMatchObject([{ text: "B", manualOnly: true }]);
    expect(current()).toMatchObject({ deliveryUncertain: true, error: i18n.t("chat.followupDeliveryUnknown") });
    expect(send).toHaveBeenCalledTimes(1);
  });

  it.each([false, true])("uses the final Claude state after a resumption when both stops fail (finished: %s)", async finished => {
    const { tab, key, current } = open("claude");
    await get().send("X", []);
    const runId = (await submitted()).runId!;
    get().queueMessage("A", ["a.png"]);
    const pending = Promise.withResolvers<boolean>();
    stop.mockReturnValueOnce(pending.promise).mockResolvedValue(false);
    const stopping = get().sendQueuedNow(current().queue[0].id, key);
    await vi.waitFor(() => expect(stop).toHaveBeenCalledWith(tab.sessionId));
    emit([
      { ...tab, runId, seq: 1, kind: "done", data: { usage: null } },
      { ...tab, runId, seq: 2, kind: "turn_resumed", data: null },
      { ...tab, runId, seq: 3, kind: "delta", data: "still running" },
    ]);
    if (finished) emit([{ ...tab, runId, seq: 4, kind: "done", data: { usage: null } }]);
    pending.resolve(false);
    await stopping;
    await tick();
    expect(stop.mock.calls).toEqual([[tab.sessionId], [runId]]);
    if (finished) {
      expect(await submitted(2)).toMatchObject({ ...tab, prompt: "A", imagePaths: ["a.png"] });
      expect(current().queue).toEqual([]);
      expect(runRouting.has(runId)).toBe(false);
      return;
    }
    expect.soft(send).toHaveBeenCalledTimes(1);
    expect.soft(runRouting.get(runId)).toBe(key);
    expect(current()).toMatchObject({ streaming: true, queue: [{ text: "A", images: ["a.png"] }] });
    expect(get().streamingByKey[key]).toBe(true);
  });

  it("settles only the Esc owner and waits for the other client's run before sending A", async () => {
    const { tab, key, current } = open();
    await get().send("X", [], { computerUse: true });
    const runId = (await submitted()).runId!;
    get().queueMessage("A", ["a.png"]);
    const pending = Promise.withResolvers<boolean>();
    stop.mockReturnValueOnce(pending.promise);
    const stopping = get().interrupt(tab);
    await vi.waitFor(() => expect(stop).toHaveBeenCalledWith(runId));
    emit([{ ...tab, runId: "other-client", seq: 1, kind: "delta", data: "Y" }]);
    expect(runRouting.get("other-client")).toBe(key);
    escape();
    await tick();
    pending.resolve(true);
    await stopping;
    expect.soft(stop).not.toHaveBeenCalledWith("other-client");
    expect.soft(runRouting.has(runId)).toBe(false);
    expect.soft(runRouting.get("other-client")).toBe(key);
    expect.soft(current().streaming).toBe(true);
    expect.soft(get().streamingByKey[key]).toBe(true);
    const other = Promise.withResolvers<boolean>();
    stop.mockReturnValueOnce(other.promise);
    const replacing = get().sendQueuedNow(current().queue[0].id, key);
    await tick();
    expect.soft(stop).toHaveBeenCalledWith("other-client");
    expect.soft(send).toHaveBeenCalledTimes(1);
    other.resolve(true);
    await replacing;
    expect(await submitted(2)).toMatchObject({ ...tab, prompt: "A", imagePaths: ["a.png"] });
    expect(runRouting.has("other-client")).toBe(false);
  });
});

it.each([
  ["stop", false], ["send now", false], ["stop", true], ["send now", true],
] as const)("waits for the other client during plugin cancellation via %s (confirmed: %s)", async (action, confirmed) => {
  const { tab, key, current } = open("codex", action + confirmed);
  const entered = Promise.withResolvers<void>();
  const gate = Promise.withResolvers<void>();
  const dispose = registerTurnHooks("test.concurrent-stop", {
    beforeTurn: () => { entered.resolve(); return gate.promise; },
  });
  const other = "other-" + tab.sessionId;
  const sending = get().send("desktop", ["a.png"]);
  try {
    await entered.promise;
    dispose();
    emit([{ ...tab, runId: other, seq: 1, kind: "delta", data: "phone" }]);
    expect(runRouting.get(other)).toBe(key);
    // Loading earlier history can renumber rows while a plugin is preparing a turn.
    const messages = current().messages.map(row => resequenceAfter(row, row.seq + 19));
    set({ bySession: { [key]: { ...current(), messages } } });
    stop.mockImplementation(async id => id === other && confirmed);
    get().queueMessage("next", ["b.png"]);
    if (action === "stop") await get().interrupt(tab);
    else await get().sendQueuedNow(current().queue[0].id, key);
    gate.resolve();
    await sending;
    expect(stop).toHaveBeenCalledExactlyOnceWith(other);
    const launched = action === "send now" && confirmed;
    expect(send.mock.calls.map(([r]) => [r.prompt, r.imagePaths])).toEqual(launched ? [["next", ["b.png"]]] : []);
    expect(runRouting.has(other)).toBe(!confirmed);
    expect(current().streaming).toBe(!confirmed || launched);
    expect(!!get().streamingByKey[key]).toBe(!confirmed || launched);
    expect(current().messages.some(row => row.text === "desktop")).toBe(false);
    expect(current().queue).toMatchObject([
      { text: "desktop", images: ["a.png"], manualOnly: true },
      ...(launched ? [] : [{ text: "next", images: ["b.png"] }]),
    ]);
    if (!confirmed) emit([{ ...tab, runId: other, seq: 2, kind: "done", data: { usage: null } }]);
    if (launched) emit([{ ...tab, runId: send.mock.calls[0][0].runId!, seq: 1, kind: "done", data: { usage: null } }]);
  } finally {
    gate.resolve();
    dispose();
    await sending;
  }
});

it("retries a renumbered prompt with its original channel, images and task type", async () => {
  const { tab, key, current } = open("codex", "resend-origin");
  await get().setProvider("codex", "A");
  await get().send("private", ["a.png"], { computerUse: true });
  const first = await submitted();
  expect(first).toMatchObject({ permission: "auto", providerId: "A", computerUse: true });
  const messages = current().messages.map(row => resequenceAfter(row, row.seq + 9));
  set({ bySession: { [key]: { ...current(), messages } } });
  emit([{ ...tab, runId: first.runId!, seq: 1, kind: "done", data: { usage: null } }]);
  await get().setProvider("codex", "B");
  expect(current().activeProvider).toBe("B");
  expect(await get().resendLastUser(key)).toBe(false);
  expect(send).toHaveBeenCalledTimes(1);
  await get().setProvider("codex", "A");
  await get().resendLastUser(key);
  expect(await submitted(2)).toMatchObject({
    ...tab, providerId: "A", computerUse: true, prompt: "private", imagePaths: ["a.png"], permission: "auto",
  });
  emit([{ ...tab, runId: send.mock.calls[1][0].runId!, seq: 1, kind: "done", data: { usage: null } }]);
});

it("restores only the failed local prompt after its row is renumbered", async () => {
  const { tab, key, current } = open("codex", "renumbered-rejection");
  await get().send("private", ["a.png"]);
  const first = await submitted();
  const original = current().messages.at(-1)!;
  const older = { seq: 1, role: "user", text: "private", images: ["a.png"], ts: original.ts };
  set({ bySession: { [key]: { ...current(), messages: appendAfterHistory([older], [original]) } } });
  emit([{ ...tab, runId: first.runId!, seq: 1, kind: "error", data: "CCGUI_CODEX_PROVIDER_CHECK_FAILED" }]);
  expect(get().drafts[key]).toBe("private");
  expect(get().composerAttachments[key].images).toEqual(["a.png"]);
  expect(current().messages).toEqual([older]);
  expect(send).toHaveBeenCalledTimes(1);
});

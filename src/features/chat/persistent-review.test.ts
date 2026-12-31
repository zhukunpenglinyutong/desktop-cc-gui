import { conversationIpc } from "./chat-ipc-test-fixture";
import { deps, resetTurn } from "./chat-turn-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "./store";
import { handleEngineEvents, unregisterRunLifecycle, type EngineEventDeps } from "./store/engine-events";
import { rememberCodexPermission } from "./store/permissions";
import { sessionKey } from "./store/persistence";
import { hasUnackedSend, runRouting, settledRuns, untrackRun } from "./store/stream";

vi.mock("@/lib/platform", async original => ({
  ...await original<typeof import("@/lib/platform")>(),
  isWeb: false,
}));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    ...conversationIpc(),
    getCliConfig: vi.fn(async () => ({ codex: { providers: { A: {}, B: {} } } })),
    listEngineModels: vi.fn(),
    setCurrentProvider: vi.fn(async () => {}),
    rememberSessionProvider: vi.fn(async () => {}),
    isSessionEffortPending: vi.fn(() => false),
    steerCodexTurn: vi.fn(),
    computerUseSetActive: vi.fn(async () => {}),
    liveRuns: vi.fn(async () => []),
    refreshSessionUsage: vi.fn(async () => null),
  },
}));

const listener = vi.hoisted(() => ({} as Pick<EngineEventDeps, "drainQueue">));
vi.mock("./store/messaging", async original => {
  const actual = await original<typeof import("./store/messaging")>();
  return {
    ...actual,
    createMessagingActions(input: Parameters<typeof actual.createMessagingActions>[0]) {
      const actions = actual.createMessagingActions(input);
      listener.drainQueue = actions.drainQueue;
      return actions;
    },
  };
});

const get = useChatStore.getState;
const engine = "codex";
const workspacePath = "/tmp/persistent-review";
const sessionId = "first-session";
const model = "gpt-6.3-astra";
const key = sessionKey(engine, sessionId, workspacePath);
const meta: SessionMeta = {
  engine, workspacePath, sessionId, model, title: "Review", filePath: "review.jsonl",
  fileSize: 1, fileMtimeMs: 1, createdAt: 1, updatedAt: 1, messageCount: 2,
  pinned: false, preview: "", customTitle: null,
};
const catalog = {
  models: [{ id: model, provider: engine }, { id: "standard", provider: engine }],
  authoritative: true,
  supportedReasoningEfforts: { [model]: ["persistent"], standard: ["medium", "high"] },
};
const requests = vi.mocked(ipc.sendMessage);
const steers = vi.mocked(ipc.steerCodexTurn);

beforeEach(() => {
  resetTurn({
    activeEngine: engine, permission: "auto", drafts: {}, composerAttachments: {},
    efforts: { codex: "high" }, models: { codex: model }, providers: {}, sessions: [],
    engines: [{
      id: engine, available: true, enabled: true, supportsImages: true, supportsComputerUse: true,
      permissions: ["manual", "auto", "plan", "bypass"],
    }],
    workspaces: [{ id: "root", name: "demo", path: workspacePath, lastOpenedAt: null, sortOrder: null, groupId: null }],
    archivedSessionKeys: {}, createdSessionKeys: {}, restoredSessionKeys: {}, nextChatModel: undefined,
    sessionContributions: {}, retryingByKey: {}, pendingPlanReviewsByKey: {},
  });
  settledRuns.clear();
  requests.mockReset().mockImplementation(async request => ({ runId: request.runId!, sessionId }));
  steers.mockReset().mockResolvedValue("accepted");
  vi.mocked(ipc.listEngineModels).mockReset().mockResolvedValue(catalog);
});

afterEach(() => {
  for (const id of runRouting.keys()) {
    unregisterRunLifecycle(id);
    untrackRun(id);
  }
});

function finish(runId: string) {
  handleEngineEvents([{ engine, workspacePath, runId, sessionId, seq: 2, kind: "done", data: { usage: null } }],
    { ...deps(), ...listener });
}

it("restores an unsent Persistent model and its effort together on a reopened session", async () => {
  useChatStore.setState({ sessions: [{ ...meta, model: "standard", effort: "high" }] });
  await get().selectSession(engine, sessionId, workspacePath);
  await get().setModel(engine, model, undefined, true);
  await get().setEffort(engine, "persistent");
  get().closeTab(engine, sessionId, workspacePath);
  await get().selectSession(engine, sessionId, workspacePath);
  await get().send("继续", []);
  expect(requests).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ model, effort: "persistent", sessionId }));
});

it("uses the explicit model picked on a Claude draft when merging into an empty Persistent draft", async () => {
  get().startNewChat(workspacePath, engine);
  await get().setEffort(engine, "persistent");
  get().startNewChat(workspacePath, "claude");
  expect(get().active).toMatchObject({ engine: "claude", sessionId: null });
  await get().setModel(engine, "standard", undefined, false);
  get().setActiveEngine(engine);
  await get().send("新对话", []);
  expect(requests).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    engine, model: "standard", effort: expect.stringMatching(/^(medium|high)$/), sessionId: null,
  }));
});

it.each([
  ["selection", "ack"], ["session", "ack"], ["selection", "event"], ["session", "event"],
])("uses provider B when %s completes first and the session ID arrives by %s", async (first, path) => {
  get().startNewChat(workspacePath, engine);
  await get().setProvider(engine, "A");
  await get().setEffort(engine, "persistent");
  if (path === "event") requests.mockImplementationOnce(async request => ({ runId: request.runId!, sessionId: null }));
  const config = Promise.withResolvers<typeof catalog>();
  vi.mocked(ipc.listEngineModels).mockReturnValueOnce(config.promise);
  const sending = get().send("第一轮", []);
  await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith(engine, workspacePath, true));
  const saved = Promise.withResolvers<void>();
  vi.mocked(ipc.setCurrentProvider).mockReturnValueOnce(saved.promise);
  const change = get().setProvider(engine, "B");
  expect(ipc.setCurrentProvider).toHaveBeenLastCalledWith(engine, "B");
  if (first === "selection") {
    saved.resolve();
    await change;
  }
  config.resolve(catalog);
  await sending;
  const runId = requests.mock.calls[0][0].runId!;
  if (path === "event") {
    expect(get().active?.sessionId).toBeNull();
    handleEngineEvents([{ engine, workspacePath, runId, sessionId, seq: 1, kind: "session", data: sessionId }], deps());
  }
  expect(get().active?.sessionId).toBe(sessionId);
  if (first === "session") {
    saved.resolve();
    await change;
  }
  finish(runId);
  await get().send("第二轮", []);
  expect(requests.mock.calls.map(([request]) => request.providerId)).toEqual(["A", "B"]);
  expect(requests.mock.calls[1][0]).toMatchObject({ sessionId, workspacePath, prompt: "第二轮", computerUse: false });
  expect(ipc.rememberSessionProvider).toHaveBeenLastCalledWith(engine, sessionId, "B");
});

it.each(["error", "stop"])("releases each plugin turn without a native session on %s", async terminal => {
  const instruction = {
    id: "review", content: "检查更新", placement: "system-tail", visibility: "internal", persistence: "session",
  } as const;
  const dispose = registerTurnHooks("test.pending-plugin", {
    beforeTurn: () => ({ promptContributions: [instruction] }),
  });
  try {
    requests.mockImplementation(async request => ({ runId: request.runId!, sessionId: null }));
    const draft = { engine, workspacePath, sessionId: null, model, effort: "persistent" as const };
    for (let i = 0; i < 10; i++) {
      await get().send("检查", [], { onStarted: vi.fn() }, draft);
      const runId = requests.mock.calls[i][0].runId!;
      expect(runRouting.get(runId)).toMatch(/^plugin:/);
      if (terminal === "stop") await get().interrupt(null, runId);
      else handleEngineEvents([{
        engine, workspacePath, runId, sessionId: null, seq: 1, kind: "error", data: "turn/start timed out",
      }], deps());
    }
    expect(runRouting.size).toBe(0);
    expect({
      sessions: Object.keys(get().bySession).filter(id => id.startsWith("plugin:")),
      streaming: Object.keys(get().streamingByKey).filter(id => id.startsWith("plugin:")),
      contributions: Object.keys(get().sessionContributions).filter(id => id.startsWith("codex/plugin:")),
    }).toEqual({ sessions: [], streaming: [], contributions: [] });
  } finally {
    dispose();
  }
});

async function start() {
  useChatStore.setState({ sessions: [meta] });
  await get().selectSession(engine, sessionId, workspacePath);
  get().setPermission("bypass");
  await get().setEffort(engine, "persistent");
  await get().send("A", []);
  const runId = requests.mock.calls[0][0].runId!;
  return { engine, sessionId, workspacePath, runId, seq: 1, kind: "codex_steer_ready" as const, data: "turn-A" };
}

function supplement(text: string, images: string[] = []) {
  const tab = get().active!;
  if (!get().trySteer(text, images, tab)) get().queueMessage(text, images, { steerOnReady: true }, tab);
}

it.each([
  ["catalog", "stop", "composer"], ["catalog", "replace", "composer"],
  ["catalog", "failure", "composer"], ["catalog", "revoke", "composer"],
  ["beforeTurn", "stop", "composer"], ["beforeTurn", "replace", "composer"],
  ["beforeTurn", "revoke", "composer"], ["beforeTurn", "revoke and restore", "composer"],
  ["catalog", "revoke and restore", "queue"], ["beforeTurn", "revoke and restore", "queue"],
])("keeps startup supplements separate during %s on %s (%s)", async (phase, action, origin) => {
  useChatStore.setState({ sessions: [meta], providers: { codex: "A" } });
  await get().selectSession(engine, sessionId, workspacePath);
  get().setPermission("bypass");
  await get().setEffort(engine, "persistent");
  const gate = Promise.withResolvers<void>();
  const hook = vi.fn(async () => {}).mockImplementationOnce(() => gate.promise);
  const dispose = phase === "beforeTurn" ? registerTurnHooks("test.wait-for-launch", { beforeTurn: hook }) : undefined;
  if (phase === "catalog") vi.mocked(ipc.listEngineModels).mockImplementationOnce(async () => {
    await gate.promise;
    if (action === "failure") throw new Error("catalog offline");
    return catalog;
  });
  const queued = origin === "queue";
  if (queued) get().queueMessage("main", ["main.png"]);
  const launch = queued
    ? get().sendQueuedNow(get().bySession[key].queue[0].id, key)
    : get().send("main", ["main.png"]);
  try {
    await vi.waitFor(() => expect(phase === "catalog" ? ipc.listEngineModels : hook).toHaveBeenCalledTimes(1));
    supplement("extra", ["extra.png"]);
    expect(get().bySession[key].codexSteer?.waiting).toMatchObject([{ text: "extra", images: ["extra.png"] }]);
    get().setDraft(key, "later");
    get().setComposerAttachments(key, { images: ["later.png"], previews: {}, error: null });
    if (action === "stop") await get().interrupt();
    if (action === "replace") {
      get().queueMessage("replacement", ["replacement.png"]);
      const replacement = get().bySession[key].queue.find(item => item.text === "replacement")!;
      await expect(get().sendQueuedNow(replacement.id, key)).resolves.toBe(true);
    }
    if (action === "revoke") get().setPermission("manual");
    if (action === "revoke and restore") {
      rememberCodexPermission({ ...get().active!, permission: "manual" });
      rememberCodexPermission({ ...get().active!, permission: "bypass" });
    }
  } finally {
    gate.resolve();
    dispose?.();
    await launch;
  }
  const sent = () => requests.mock.calls.map(([request]) => [request.prompt, request.imagePaths]);
  const expected = action === "replace" ? [["replacement", ["replacement.png"]]] : [];
  expect(sent()).toEqual(expected);
  expect(steers).not.toHaveBeenCalled();
  expect(ipc.interruptSession).not.toHaveBeenCalled();
  if (action === "replace") finish(requests.mock.calls[0][0].runId!);
  const session = get().bySession[key];
  expect(session.streaming).toBe(false);
  expect(get().streamingByKey[key]).toBeFalsy();
  expect(hasUnackedSend(key)).toBe(false);
  expect(session.messages.map(row => row.text)).toEqual(action === "replace" ? ["replacement"] : []);
  const source = { workspacePath, permission: "bypass", provider: "A" };
  expect(session.queue).toMatchObject([
    { text: "main", images: ["main.png"], source },
    { text: "extra", images: ["extra.png"], source },
  ]);
  expect.soft(session.queue[1].manualOnly).toBe(true);
  if (!action.startsWith("revoke")) {
    await expect(get().sendQueuedNow(session.queue[0].id, key)).resolves.toBe(true);
    expected.push(["main", ["main.png"]]);
    expect(sent()).toEqual(expected);
    finish(requests.mock.calls.at(-1)![0].runId!);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(sent()).toEqual(expected);
  }
  expect(get().drafts[key]).toBe("later");
  expect(get().composerAttachments[key]?.images).toEqual(["later.png"]);
  get().setDraft(key, "");
  get().setComposerAttachments(key, { images: [], previews: {}, error: null });
  await get().send("later", ["later.png"]);
  expected.push(["later", ["later.png"]]);
  expect(sent()).toEqual(expected);
  for (const [request] of requests.mock.calls) {
    expect(request).toMatchObject({
      engine, sessionId, workspacePath, providerId: "A", computerUse: false,
      permission: action === "revoke" ? "manual" : "bypass",
    });
  }
  finish(requests.mock.calls.at(-1)![0].runId!);
  expect(steers).not.toHaveBeenCalled();
  expect(get().bySession[key].queue.at(-1)).toMatchObject({ text: "extra", images: ["extra.png"], manualOnly: true });
});

it.each(["provider change", "provider round trip", "permission round trip"])(
  "holds the second live supplement after a %s while the first is in flight",
  async change => {
    useChatStore.setState({ providers: { codex: "A" } });
    const ready = await start();
    handleEngineEvents([ready], deps());
    const receipt = Promise.withResolvers<"accepted">();
    steers.mockReturnValueOnce(receipt.promise);
    supplement("first");
    supplement("second", ["private.png"]);
    get().setDraft(key, "later");
    expect(steers).toHaveBeenCalledTimes(1);
    if (change === "permission round trip") {
      get().setPermission("manual");
      get().setPermission("bypass");
    } else {
      await get().setProvider(engine, "B");
      if (change === "provider round trip") await get().setProvider(engine, "A");
    }
    receipt.resolve("accepted");
    await vi.waitFor(() => expect(get().bySession[key].pendingSteers?.length ?? 0).toBe(0));
    finish(ready.runId);
    expect(steers.mock.calls.map(([request]) => request.prompt)).toEqual(["first"]);
    expect(get().bySession[key].queue).toMatchObject([{
      text: "second", images: ["private.png"], manualOnly: true,
      source: { workspacePath, provider: "A", permission: "bypass" },
    }]);
    expect(get().drafts[key]).toBe("later");
    get().setDraft(key, "");
    await get().send("later", []);
    expect(requests.mock.calls.map(([request]) => request.prompt)).toEqual(["A", "later"]);
    expect(requests.mock.calls[1][0]).toMatchObject({
      providerId: change === "provider change" ? "B" : "A", permission: "bypass", sessionId, workspacePath, imagePaths: null,
    });
  },
);

it.each(["error", "done", "stop"])("keeps unsent startup input for manual retry after %s", async terminal => {
  const ready = await start();
  supplement("可以，继续", ["extra.png"]);
  const item = { text: "可以，继续", images: ["extra.png"] };
  expect(get().bySession[key].codexSteer?.waiting).toMatchObject([item]);
  if (terminal === "stop") await get().interrupt();
  else if (terminal === "done") finish(ready.runId);
  else handleEngineEvents([{ ...ready, kind: "error", data: "turn/start timed out" }], { ...deps(), ...listener });
  handleEngineEvents([{ ...ready, seq: 3 }], deps());
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(requests.mock.calls.map(([request]) => [request.prompt, request.imagePaths])).toEqual([["A", null]]);
  expect(steers).not.toHaveBeenCalled();
  expect(get().bySession[key]).toMatchObject({ streaming: false, queue: [{ ...item, manualOnly: true }] });
  if (terminal === "error") expect(get().bySession[key].error).toContain("turn/start timed out");
});

it("sends startup and live supplements in order, waiting for each earlier response", async () => {
  const ready = await start();
  const first = Promise.withResolvers<"accepted">();
  const second = Promise.withResolvers<"accepted">();
  steers.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  supplement("one", ["1.png"]);
  supplement("two");
  expect(steers).not.toHaveBeenCalled();
  handleEngineEvents([ready], deps());
  supplement("three", ["3.png"]);
  const prompts = () => steers.mock.calls.map(([request]) => request.prompt);
  expect.soft(prompts()).toEqual(["one"]);
  first.resolve("accepted");
  await vi.waitFor(() => expect(steers.mock.calls.length).toBeGreaterThanOrEqual(2));
  expect.soft(prompts()).toEqual(["one", "two"]);
  second.resolve("accepted");
  await vi.waitFor(() => expect(steers).toHaveBeenCalledTimes(3));
  expect(steers.mock.calls.map(([request]) => [request.prompt, request.imagePaths])).toEqual([
    ["one", ["1.png"]], ["two", []], ["three", ["3.png"]],
  ]);
  for (const [request] of steers.mock.calls) {
    expect(request).toMatchObject({
      runId: ready.runId, turnId: ready.data, sessionId, workspacePath, permission: "bypass",
    });
  }
  expect(requests).toHaveBeenCalledTimes(1);
  expect(get().bySession[key]).toMatchObject({ queue: [], streaming: true });
});

it.each(["done", "stop", "permission", "close and revoke"])(
  "rechecks a pending supplement before dispatch after %s",
  async action => {
    const ready = await start();
    const pending = Promise.withResolvers<"accepted">();
    steers.mockReturnValueOnce(pending.promise);
    handleEngineEvents([ready], deps());
    supplement("first");
    supplement("held", ["private.png"]);
    if (action === "done") finish(ready.runId);
    if (action === "stop") await get().interrupt();
    if (action === "permission") get().setPermission("manual");
    if (action === "close and revoke") {
      get().closeTab(engine, sessionId, workspacePath);
      const storageKey = "ccgui-next.codexPermission:v1:" + JSON.stringify([workspacePath, sessionId]);
      const oldValue = localStorage.getItem(storageKey);
      localStorage.setItem(storageKey, "manual");
      window.dispatchEvent(new StorageEvent("storage", { key: storageKey, newValue: "manual", oldValue }));
      await get().selectSession(engine, sessionId, workspacePath);
    }
    pending.resolve("accepted");
    await vi.waitFor(() => expect(get().bySession[key].pendingSteers?.length ?? 0).toBe(0));
    expect(steers.mock.calls.map(([request]) => request.prompt)).toEqual(["first"]);
    expect(requests).toHaveBeenCalledTimes(1);
    const restored = get().drafts[key] === "held" && get().composerAttachments[key]?.images[0] === "private.png";
    if (!restored) expect(get().bySession[key].queue).toMatchObject([
      { text: "held", images: ["private.png"], manualOnly: true },
    ]);
  },
);

it("preserves an uncertain receipt on its own row despite an unavailable second supplement", async () => {
  const ready = await start();
  handleEngineEvents([ready], deps());
  const first = Promise.withResolvers<"uncertain">();
  const second = Promise.withResolvers<"unavailable">();
  steers.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  supplement("one", ["a.png"]);
  supplement("two");
  second.resolve("unavailable");
  await second.promise;
  first.resolve("uncertain");
  await vi.waitFor(() => expect(get().bySession[key].pendingSteers?.length ?? 0).toBe(0));
  finish(ready.runId);
  const session = get().bySession[key];
  expect(session.messages.find(row => row.text === "one")).toMatchObject({
    role: "user", images: ["a.png"], steerUncertain: true,
  });
  expect(session.deliveryUncertain).toBe(true);
  expect(session.error).toBeTruthy();
  expect(requests).toHaveBeenCalledTimes(1);
});

it("marks only A's row when B has already reported its supplement unavailable", async () => {
  const a = await start();
  handleEngineEvents([a], deps());
  const first = Promise.withResolvers<"uncertain">();
  steers.mockReturnValueOnce(first.promise).mockResolvedValueOnce("unavailable");
  supplement("for A", ["a.png"]);
  finish(a.runId);
  await get().send("B", []);
  const b = { ...a, runId: requests.mock.calls[1][0].runId!, data: "turn-B" };
  handleEngineEvents([b], deps());
  supplement("for B", ["b.png"]);
  await vi.waitFor(() => expect(get().drafts[key]).toBe("for B"));
  expect(steers.mock.calls.map(([request]) => request.runId)).toEqual([a.runId, b.runId]);
  first.resolve("uncertain");
  await vi.waitFor(() => expect(get().bySession[key].pendingSteers?.length ?? 0).toBe(0));
  finish(b.runId);
  const rows = get().bySession[key].messages;
  expect(rows.find(row => row.text === "for A")).toMatchObject({ images: ["a.png"], steerUncertain: true });
  expect(rows.find(row => row.text === "B")).not.toMatchObject({ steerUncertain: true });
  expect(get().drafts[key]).toBe("for B");
  expect(get().composerAttachments[key]?.images).toEqual(["b.png"]);
  expect(requests).toHaveBeenCalledTimes(2);
});

it("rechecks the queue when A's final receipt arrives after ordinary B has ended", async () => {
  const ready = await start();
  handleEngineEvents([ready], deps());
  const pending = Promise.withResolvers<"accepted">();
  steers.mockReturnValueOnce(pending.promise);
  supplement("addition");
  finish(ready.runId);
  await get().setEffort(engine, "high");
  await get().send("B", []);
  expect(requests).toHaveBeenCalledTimes(2);
  get().queueMessage("C", ["c.png"]);
  finish(requests.mock.calls[1][0].runId!);
  expect(get().bySession[key]).toMatchObject({ streaming: false, queue: [{ text: "C" }] });
  pending.resolve("accepted");
  await vi.waitFor(() => expect(requests).toHaveBeenCalledTimes(3));
  expect(requests.mock.calls.map(([request]) => request.prompt)).toEqual(["A", "B", "C"]);
  expect(requests.mock.calls[2][0]).toMatchObject({
    sessionId, workspacePath, effort: "high", permission: "bypass", computerUse: false, imagePaths: ["c.png"],
  });
  expect(get().bySession[key]).toMatchObject({ streaming: true, queue: [] });
  expect(steers).toHaveBeenCalledTimes(1);
});

it.each(["done", "error"] as const)("keeps startup input for its owner when a second run reports %s", async kind => {
  const ready = await start();
  supplement("addition", ["note.png"]);
  const other = { engine, workspacePath, runId: "mobile-" + kind, sessionId };
  handleEngineEvents([
    { ...other, seq: 1, kind: "launch", data: {} },
    { ...other, seq: 2, kind, data: kind === "error" ? "mobile error" : { usage: null } },
  ], { ...deps(), ...listener });
  expect(get().bySession[key].streaming).toBe(true);
  handleEngineEvents([ready], deps());
  await Promise.resolve();
  expect(steers).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    runId: ready.runId, turnId: ready.data, prompt: "addition", imagePaths: ["note.png"],
  }));
  expect(get().bySession[key].queue).toEqual([]);
  finish(ready.runId);
});

it("keeps a supplement inside its original turn after a later prompt arrives", async () => {
  const ready = await start();
  handleEngineEvents([ready], deps());
  const session = get().bySession[key];
  const seq = session.messages.at(-1)!.seq + 1;
  const other = { seq, role: "user", text: "other", ts: null };
  const reply = { seq: seq + 1, role: "assistant", text: "their answer", ts: null };
  useChatStore.setState({ bySession: { [key]: { ...session, messages: [...session.messages, other, reply] } } });
  supplement("addition");
  await Promise.resolve();
  expect(steers).toHaveBeenCalledOnce();
  const rows = get().bySession[key].messages;
  expect(rows.map(row => row.text)).toEqual(["A", "addition", "other", "their answer"]);
  expect(rows[1].steerId).toBeTruthy();
  expect(rows.every((row, index) => !index || row.seq > rows[index - 1].seq)).toBe(true);
  finish(ready.runId);
});

it("holds the failed launch when a second run ends after a catalog failure", async () => {
  useChatStore.setState({ sessions: [meta] });
  await get().selectSession(engine, sessionId, workspacePath);
  await get().setEffort(engine, "persistent");
  const check = Promise.withResolvers<typeof catalog>();
  vi.mocked(ipc.listEngineModels).mockReturnValueOnce(check.promise);
  const sending = get().send("desktop", ["a.png"]);
  await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith(engine, workspacePath, true));
  const other = { engine, workspacePath, runId: "phone-lookup", sessionId };
  handleEngineEvents([{ ...other, seq: 1, kind: "delta", data: "answer" }], deps());
  expect(runRouting.get(other.runId)).toBe(key);
  get().setDraft(key, "later");
  check.reject(new Error("catalog unavailable"));
  await sending;
  expect(get().bySession[key].streaming).toBe(true);
  expect(get().streamingByKey[key]).toBe(true);
  expect(get().bySession[key].queue).toMatchObject([{ text: "desktop", images: ["a.png"], manualOnly: true }]);
  finish(other.runId);
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(requests).not.toHaveBeenCalled();
  expect(get().drafts[key]).toBe("later");
});

it.each(["done", "error"] as const)("releases the startup target after its own %s while another run continues", async kind => {
  const ready = await start();
  const other = { engine, workspacePath, runId: "ongoing-" + kind, sessionId };
  handleEngineEvents([
    { ...other, seq: 1, kind: "launch", data: {} },
    { ...ready, seq: 2, kind, data: kind === "error" ? "desktop error" : { usage: null } },
  ], { ...deps(), ...listener });
  expect(get().bySession[key].streaming).toBe(true);
  supplement("next");
  expect(get().bySession[key].codexSteer).toBeUndefined();
  expect(get().bySession[key].queue[0].manualOnly).toBeFalsy();
  expect(steers).not.toHaveBeenCalled();
  finish(other.runId);
  await vi.waitFor(() => expect(requests).toHaveBeenCalledTimes(2));
  expect(requests.mock.calls[1][0].prompt).toBe("next");
  finish(requests.mock.calls[1][0].runId!);
});

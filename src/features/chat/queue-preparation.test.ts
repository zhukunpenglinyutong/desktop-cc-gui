import { engineDeps, resetStore, WS } from "./chat-store-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { clearSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { handleEngineEvents, type EngineEventDeps } from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";

const queue = vi.hoisted(() => ({} as Pick<EngineEventDeps, "drainQueue">));
vi.mock("./store/messaging", async original => {
  const api = await original<typeof import("./store/messaging")>();
  return {
    ...api,
    createMessagingActions(input: Parameters<typeof api.createMessagingActions>[0]) {
      const actions = api.createMessagingActions(input);
      queue.drainQueue = actions.drainQueue;
      return actions;
    },
  };
});

const { getState: get, setState: set } = useChatStore;
const tab = { engine: "codex", sessionId: "queued-preparation", workspacePath: WS };
const key = sessionKey(tab.engine, tab.sessionId, WS);

function finish(runId: string) {
  handleEngineEvents([{ ...tab, runId, seq: 2, kind: "done", data: { usage: null } }], {
    ...engineDeps(), ...queue,
  });
}

beforeEach(() => {
  resetStore();
  set({
    active: tab, activeEngine: tab.engine, openTabs: [tab],
    permission: "auto", bySession: { [key]: { ...EMPTY_SESSION, activeProvider: "A" } },
  });
  vi.mocked(ipc.sendMessage).mockImplementation(async args => ({ runId: args.runId!, sessionId: tab.sessionId }));
});

afterEach(() => {
  clearSelectedBot(WS, tab.sessionId);
  resetStore();
});

it("pauses queued images when the selected provider changes before delivery", async () => {
  get().queueMessage("private", ["photo"], undefined, tab);
  await get().setProvider(tab.engine, "B");
  await queue.drainQueue(key);
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  const queued = get().bySession[key].queue[0];
  expect(queued).toMatchObject({ text: "private", images: ["photo"], manualOnly: true });
  await get().setProvider(tab.engine, "A");
  await queue.drainQueue(key);
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  expect(await get().sendQueuedNow(queued.id, key)).toBe(true);
  expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ providerId: "A", imagePaths: ["photo"] }));
  finish(vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!);
});

it("cancels a local beforeTurn without interrupting a native session", async () => {
  const waiting = Promise.withResolvers<void>();
  const entered = Promise.withResolvers<void>();
  const dispose = registerTurnHooks("test.local-stop", {
    beforeTurn: () => { entered.resolve(); return waiting.promise; },
  });
  try {
    const attempt = get().send("draft", []);
    await entered.promise;
    await get().interrupt();
    waiting.resolve();
    expect(await attempt).toBe(false);
    expect(ipc.interruptSession).not.toHaveBeenCalled();
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  } finally {
    waiting.resolve();
    dispose();
  }
});

it("keeps two submissions in order while the first awaits a built-in agent", async () => {
  const agent = { id: "demo", name: "Demo", icon: "🤖", prompt: "Assist", promptHash: "demo" };
  const gate = Promise.withResolvers<typeof agent>();
  vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReset().mockResolvedValue(agent).mockReturnValueOnce(gate.promise);
  selectSelectedBot(WS, tab.sessionId, {
    id: agent.id, name: agent.name, source: "builtIn", avatar: { type: "emoji", value: agent.icon },
  });
  const first = get().send("first", []);
  const second = get().send("second", ["photo"]);
  try {
    expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledTimes(1);
    expect(get().bySession[key].queue).toMatchObject([{ text: "second", images: ["photo"] }]);
  } finally {
    gate.resolve(agent);
    await Promise.all([first, second]);
  }
  expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  const calls = vi.mocked(ipc.sendMessage).mock.calls;
  expect(calls[0][0].prompt).toMatch(/^first/);
  finish(calls[0][0].runId!);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
  expect(calls[1][0]).toMatchObject({ prompt: expect.stringMatching(/^second/), imagePaths: ["photo"] });
  finish(calls[1][0].runId!);
});

import { conversationIpc } from "../chat-ipc-test-fixture";
import { deps, resetTurn } from "../chat-turn-test-fixture";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { SessionErrorBanner } from "../components/SessionErrorBanner";
import { useComposerActions } from "../components/use-composer-actions";
import { sessionKey, useChatStore } from "../store";
import { handleEngineEvents, unregisterRunLifecycle, type EngineEventDeps } from "./engine-events";
import { EMPTY_SESSION, runRouting, settledRuns, untrackRun } from "./stream";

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
    computerUseSetActive: vi.fn(async () => {}),
    steerCodexTurn: vi.fn(),
    liveRuns: vi.fn(async () => []),
  },
}));

const queue = vi.hoisted(() => ({} as Pick<EngineEventDeps, "drainQueue">));
vi.mock("./messaging", async original => {
  const actual = await original<typeof import("./messaging")>();
  return {
    ...actual,
    createMessagingActions(input: Parameters<typeof actual.createMessagingActions>[0]) {
      const actions = actual.createMessagingActions(input);
      queue.drainQueue = actions.drainQueue;
      return actions;
    },
  };
});

const engine = "codex";
const workspacePath = "/tmp/review-submission";
const sessionId = "review-session";
const model = "gpt-6.3-astra";
const tab = { engine, sessionId, workspacePath };
const key = sessionKey(engine, sessionId, workspacePath);
const draftKey = sessionKey(engine, null, workspacePath);
const catalog = {
  authoritative: true, models: [{ id: model, provider: engine }],
  supportedReasoningEfforts: { [model]: ["persistent"] },
};
const get = useChatStore.getState;
const send = vi.mocked(ipc.sendMessage);
let root: Root;
let container: HTMLDivElement;
let actions: ReturnType<typeof useComposerActions>;

function Composer() {
  const active = useChatStore(s => s.active)!;
  const id = sessionKey(active.engine, active.sessionId, active.workspacePath);
  const session = useChatStore(s => s.bySession[id]);
  const images = useChatStore(s => s.composerAttachments[id]?.images);
  actions = useComposerActions({
    active, sessionKey: id, streaming: !!session?.streaming, images: images ?? [],
    clearImages: () => get().setComposerAttachments(id, null),
    importImageFiles: vi.fn(), supportsImages: true, composerInputRef: { current: null },
  });
  return session?.error ? createElement(SessionErrorBanner, {
    active, message: session.error, onDismiss: () => get().dismissSessionError(id),
  }) : null;
}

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
    sessionContributions: {}, retryingByKey: {}, pendingPlanReviewsByKey: {}, actionError: null,
  });
  settledRuns.clear();
  send.mockReset().mockImplementation(async request => ({ runId: request.runId!, sessionId }));
  vi.mocked(ipc.listEngineModels).mockReset().mockResolvedValue(catalog);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  for (const runId of runRouting.keys()) {
    unregisterRunLifecycle(runId);
    untrackRun(runId);
  }
});

async function enter(id: string, text: string, images?: string[]) {
  await act(async () => {
    actions.handleDraftChange(text);
    if (images) get().setComposerAttachments(id, { images, previews: {}, error: null });
  });
}

async function submit(id: string) {
  await act(async () => actions.submit(get().drafts[id]));
}

async function finish(runId: string) {
  await act(async () => {
    handleEngineEvents([{ ...tab, runId, seq: 2, kind: "done", data: { usage: null } }], { ...deps(), ...queue });
    await new Promise(resolve => setTimeout(resolve, 0));
  });
}

async function openSession() {
  useChatStore.setState({
    active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION, activeProvider: "A" } },
  });
  get().setPermission("bypass");
  await get().setEffort(engine, "persistent");
  await act(async () => root.render(createElement(Composer)));
}

describe.each(["A", null])("composer origin channel %s", provider => {
  it.each([
    { computerUse: true, text: "/ccgui-cua private A", images: [] },
    { computerUse: false, text: "private A", images: ["private.png"] },
  ])("keeps the original input separate after a switch to B (computer use $computerUse)", async ({ computerUse, text, images }) => {
    get().startNewChat(workspacePath, engine);
    if (provider) await get().setProvider(engine, provider);
    get().setPermission("bypass");
    await get().setEffort(engine, "persistent");
    const gate = Promise.withResolvers<typeof catalog>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(gate.promise);
    await act(async () => root.render(createElement(Composer)));
    await enter(draftKey, text, images);
    await submit(draftKey);
    await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith(engine, workspacePath, true));
    await act(async () => { await get().setProvider(engine, "B"); });
    await enter(draftKey, "C");
    await act(async () => gate.reject(new Error("catalog offline")));
    const original = {
      text: "private A", images, computerUse, manualOnly: true,
      source: { engine, provider, permission: "bypass", workspacePath },
    };
    expect(send).not.toHaveBeenCalled();
    expect(get().bySession[draftKey]).toMatchObject({ streaming: false, queue: [original] });
    expect(get().drafts[draftKey]).toBe("C");
    expect(get().composerAttachments[draftKey]?.images).toBeUndefined();

    await submit(draftKey);
    await vi.waitFor(() => expect(get().active?.sessionId).toBe(sessionId));
    expect(send).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      engine, workspacePath, sessionId: null, prompt: "C", providerId: "B", effort: "persistent",
      imagePaths: null, permission: "bypass", computerUse: false,
    }));
    await finish(send.mock.calls[0][0].runId!);
    expect(get().bySession[key]).toMatchObject({ streaming: false, queue: [original] });
    expect(send).toHaveBeenCalledTimes(1);
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
    expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
  });
});

describe.each([
  "CCGUI_CODEX_PROVIDER_CHECK_FAILED",
  "CCGUI_CODEX_PROVIDER_MISSING:custom",
  'CCGUI_CODEX_PROVIDER_CONFLICT:{"requiredProvider":"custom","providerId":"A","modelProvider":"relay"}',
])("ordinary composer retry after %s", data => {
  it.each(["visible", "dismissed", "expired"])("sends edited A before queued computer use B with the banner %s", async banner => {
    await openSession();
    await enter(key, "A", ["a.png"]);
    await submit(key);
    const original = {
      ...tab, prompt: "A", imagePaths: ["a.png"], providerId: "A",
      permission: "bypass", computerUse: false, effort: "persistent",
    };
    await vi.waitFor(() => expect(send).toHaveBeenCalledExactlyOnceWith(expect.objectContaining(original)));
    await enter(key, "/ccgui-cua B");
    await submit(key);
    const queued = {
      text: "B", images: [], computerUse: true,
      source: { engine, workspacePath, provider: "A", permission: "bypass" },
    };
    expect(get().bySession[key].queue).toMatchObject([queued]);
    expect(get().bySession[key].queue[0].manualOnly).toBeFalsy();
    if (banner === "expired") vi.useFakeTimers();
    await act(async () => {
      handleEngineEvents([{
        ...tab, runId: send.mock.calls[0][0].runId!, seq: 1, kind: "error", data,
      }], { ...deps(), ...queue });
    });
    expect(container.querySelector('[role="alert"]')).not.toBeNull();
    expect(get().drafts[key]).toBe("A");
    expect(get().composerAttachments[key]?.images).toEqual(["a.png"]);
    if (banner === "dismissed") {
      await act(async () => container.querySelector<HTMLButtonElement>('[role="alert"] button[aria-label]')!.click());
    } else if (banner === "expired") {
      await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
      vi.useRealTimers();
    }
    expect(!!container.querySelector('[role="alert"]')).toBe(banner === "visible");
    expect(send).toHaveBeenCalledTimes(1);
    await enter(key, "A2");
    await submit(key);
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(2));
    expect(send.mock.calls[1][0]).toMatchObject({ ...original, prompt: "A2" });
    expect(get().bySession[key].queue).toMatchObject([queued]);
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
    expect(ipc.steerCodexTurn).not.toHaveBeenCalled();
  });
});

it("requires the original channel when Send Now follows cancellation during model validation", async () => {
  await openSession();
  const gate = Promise.withResolvers<typeof catalog>();
  vi.mocked(ipc.listEngineModels).mockReturnValueOnce(gate.promise);
  await enter(key, "/ccgui-cua private A");
  await submit(key);
  try {
    await vi.waitFor(() => expect(ipc.listEngineModels).toHaveBeenCalledWith(engine, workspacePath, true));
    await act(async () => { await get().setProvider(engine, "B"); });
    await act(async () => { await get().interrupt(); });
    const [held] = get().bySession[key].queue;
    expect(held).toMatchObject({
      text: "private A", images: [], computerUse: true, manualOnly: true,
      source: { engine, workspacePath, permission: "bypass", provider: "A" },
    });
    await act(async () => { await expect(get().sendQueuedNow(held.id, key)).resolves.toBe(false); });
    expect(send).not.toHaveBeenCalled();
    await act(async () => { await get().setProvider(engine, "A"); });
    await act(async () => { await expect(get().sendQueuedNow(held.id, key)).resolves.toBe(true); });
  } finally {
    await act(async () => gate.resolve(catalog));
  }
  expect(send).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    ...tab, providerId: "A", permission: "bypass", prompt: "private A", imagePaths: null, computerUse: true,
  }));
});

it("keeps a rejected supplement and its image on A when retrying from the composer", async () => {
  await openSession();
  await enter(key, "main");
  await submit(key);
  await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
  const runId = send.mock.calls[0][0].runId!;
  await act(async () => {
    handleEngineEvents([{ ...tab, runId, seq: 1, kind: "codex_steer_ready", data: "turn-A" }], { ...deps(), ...queue });
  });
  vi.mocked(ipc.steerCodexTurn).mockResolvedValueOnce("rejected");
  await enter(key, "extra", ["private.png"]);
  await submit(key);
  expect(ipc.steerCodexTurn).toHaveBeenCalledExactlyOnceWith({
    runId, turnId: "turn-A", sessionId, workspacePath, permission: "bypass", prompt: "extra", imagePaths: ["private.png"],
  });
  await finish(runId);
  await act(async () => { await get().setProvider(engine, "B"); });
  await submit(key);
  expect(send).toHaveBeenCalledTimes(1);
  expect(get().drafts[key]).toBe("extra");
  expect(get().composerAttachments[key]?.images).toEqual(["private.png"]);
  await act(async () => { await get().setProvider(engine, "A"); });
  await submit(key);
  await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(2));
  expect(send.mock.calls[1][0]).toMatchObject({
    ...tab, providerId: "A", permission: "bypass", prompt: "extra", imagePaths: ["private.png"], computerUse: false,
  });
  expect(ipc.steerCodexTurn).toHaveBeenCalledTimes(1);
});

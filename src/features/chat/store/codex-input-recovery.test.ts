import { resetStore, WS } from "../chat-store-test-fixture";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { listenEngineEvents } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import { useComposerActions } from "../components/use-composer-actions";
import { sessionKey, useChatStore } from "../store";
import { unregisterRunLifecycle } from "./engine-lifecycle";
import { EMPTY_SESSION, runRouting } from "./stream";

vi.mock("@/lib/platform", async original => ({
  ...(await original<typeof import("@/lib/platform")>()),
  isWeb: false,
}));

const tab = { engine: "codex", sessionId: "recovery", workspacePath: WS };
const key = sessionKey(tab.engine, tab.sessionId, WS);
const providerId = "channel-12";
const source = { engine: tab.engine, workspacePath: WS, provider: providerId };
const prompt = "打开计算器";
const imagePaths = ["calc.png"];
const { getState: get, setState: set } = useChatStore;
const current = () => get().bySession[key];
const send = vi.mocked(ipc.sendMessage);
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
  set({
    active: tab, activeEngine: tab.engine, openTabs: [tab], permission: "auto",
    sessions: [], composerAttachments: {}, actionError: null,
    engines: [{
      id: tab.engine, available: true, enabled: true, supportsImages: true,
      supportsComputerUse: true, permissions: ["auto", "manual", "bypass"],
    }],
    bySession: { [key]: { ...EMPTY_SESSION, activeProvider: providerId } },
  });
});

afterEach(() => {
  for (const runId of runRouting.keys()) unregisterRunLifecycle(runId);
  vi.unstubAllGlobals();
});

async function retryDraft() {
  let submit!: ReturnType<typeof useComposerActions>["submit"];
  function Composer() {
    submit = useComposerActions({
      active: tab, sessionKey: key, streaming: current().streaming,
      images: get().composerAttachments[key]?.images ?? [],
      clearImages: () => get().setComposerAttachments(key, null),
      importImageFiles: vi.fn(), supportsImages: true, composerInputRef: { current: null },
    }).submit;
    return null;
  }
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const root = createRoot(document.createElement("div"));
  try {
    await act(async () => root.render(createElement(Composer)));
    await act(async () => submit(get().drafts[key]));
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(2));
  } finally {
    await act(async () => root.unmount());
  }
}

function failProvider(data: string) {
  expect(send).toHaveBeenCalledTimes(1);
  const { runId } = send.mock.calls[0][0];
  emit([{ ...tab, runId: runId!, seq: 1, kind: "error", data }]);
  expect(current().streaming).toBe(false);
  expect(send).toHaveBeenCalledTimes(1);
  vi.mocked(ipc.computerUseSetActive).mockClear();
}

describe.each([
  "CCGUI_CODEX_PROVIDER_CHECK_FAILED",
  "CCGUI_CODEX_PROVIDER_MISSING:custom",
  'CCGUI_CODEX_PROVIDER_CONFLICT:{"requiredProvider":"custom","providerId":"channel-12","modelProvider":"relay"}',
])("Codex input recovery after %s", error => {
  it("restores the computer-use draft and retries it before later queue entries", async () => {
    get().queueMessage(prompt, imagePaths, { computerUse: true });
    await get().sendQueuedNow(current().queue[0].id, key, tab);
    const request = { ...tab, providerId, prompt, imagePaths, computerUse: true };
    expect(send.mock.calls[0][0]).toMatchObject(request);
    get().queueMessage("B", []);
    failProvider(error);
    expect(current().codexProviderConflict?.restored).toBeUndefined();
    get().dismissSessionError(key);

    expect(get().drafts[key]).toBe(prompt);
    expect(get().composerAttachments[key].images).toEqual(imagePaths);
    expect(current().recoveredInput).toMatchObject({ text: prompt, images: imagePaths, source, computerUse: true });
    expect(current().messages.filter(row => row.role === "user")).toHaveLength(0);
    await retryDraft();
    expect(send.mock.calls[1][0]).toMatchObject(request);
    expect(ipc.computerUseSetActive).toHaveBeenCalledWith(true);
    expect(current().queue.map(item => item.text)).toEqual(["B"]);
    expect(current().messages.filter(row => row.role === "user")).toHaveLength(1);
  });

  it("keeps a newer composer draft and the original computer-use task separately", async () => {
    await get().send(prompt, imagePaths, { computerUse: true });
    get().setDraft(key, "新草稿");
    get().setComposerAttachments(key, { images: ["new.png"], previews: {}, error: null });
    failProvider(error);
    expect(current().queue).toMatchObject([{
      text: prompt, images: imagePaths, source, manualOnly: true, computerUse: true,
    }]);
    expect(current().recoveredInput).toBeUndefined();
    expect(current().messages.filter(row => row.role === "user")).toHaveLength(0);
    get().dismissSessionError(key);
    await get().sendQueuedNow(current().queue[0].id, key, tab);
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({ ...tab, providerId, prompt, imagePaths, computerUse: true });
    expect(ipc.computerUseSetActive).toHaveBeenCalledWith(true);
    expect(get().drafts[key]).toBe("新草稿");
    expect(get().composerAttachments[key].images).toEqual(["new.png"]);
    expect(current().queue).toEqual([]);
  });
});

it("keeps a literal command in ordinary mode when the provider error precedes the launch receipt", async () => {
  const text = "/ccgui-cua 打开计算器";
  const receipt = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
  send.mockReturnValueOnce(receipt.promise);
  const pending = get().send(text, [], { computerUse: false });
  await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
  failProvider("CCGUI_CODEX_PROVIDER_CHECK_FAILED");
  receipt.resolve({ runId: send.mock.calls[0][0].runId!, sessionId: tab.sessionId });
  await pending;

  expect(get().drafts[key]).toBe(text);
  expect(current().recoveredInput).toMatchObject({ text, source, computerUse: false });
  await retryDraft();
  expect(send.mock.calls[1][0]).toMatchObject({ ...tab, providerId, prompt: text, computerUse: false });
  expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
});

it("does not retry the native compaction command as a user message after a history error", async () => {
  get().setDraft(key, "新草稿");
  send.mockRejectedValueOnce("CCGUI_CODEX_HISTORY_RECOVERY_FAILED");
  await get().compactContext(key);
  expect(send).toHaveBeenCalledOnce();
  expect(send.mock.calls[0][0].prompt).toBe("/compact");
  expect(current().messages).toEqual([]);
  expect(current().queue).toEqual([]);
  expect(get().drafts[key]).toBe("新草稿");
  expect(current().recoveredInput).toBeUndefined();
  expect(current().compaction).toBeNull();
});

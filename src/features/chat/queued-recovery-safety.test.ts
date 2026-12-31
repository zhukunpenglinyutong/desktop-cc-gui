import { resetStore, WS } from "./chat-store-test-fixture";
import { act, createElement, type ChangeEvent } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { listenEngineEvents } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import { useComposerActions } from "./components/use-composer-actions";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION } from "./store/stream";

vi.mock("@/lib/platform", async original => ({
  ...(await original<typeof import("@/lib/platform")>()),
  isWeb: false,
}));

const tab = { engine: "codex", sessionId: "retry", workspacePath: WS };
const key = sessionKey(tab.engine, tab.sessionId, WS);
const { getState: get, setState: set } = useChatStore;
const current = () => get().bySession[key];
const send = vi.mocked(ipc.sendMessage);
const historyFailure = () => Error("CCGUI_CODEX_HISTORY_RECOVERY_FAILED");
let emit: Parameters<typeof listenEngineEvents>[0];
let container: HTMLDivElement;
let root: Root;

beforeAll(async () => {
  await get().init();
  emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
});

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.clearAllMocks();
  resetStore();
  send.mockReset().mockImplementation(async request => ({
    runId: request.runId!, sessionId: request.sessionId,
  }));
  set({
    active: tab, openTabs: [tab], activeEngine: tab.engine, permission: "auto",
    engines: [{
      id: tab.engine, available: true, enabled: true, supportsImages: true, supportsComputerUse: true,
      permissions: ["auto", "manual", "bypass"],
    }],
    bySession: { [key]: { ...EMPTY_SESSION } }, composerAttachments: {}, sessions: [], actionError: null,
  });
  container = document.createElement("div");
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

function Composer() {
  const active = useChatStore(s => s.active);
  const draft = useChatStore(s => s.drafts[key] ?? "");
  const images = useChatStore(s => s.composerAttachments[key]?.images);
  const streaming = useChatStore(s => s.bySession[key].streaming);
  const { handleDraftChange, submit } = useComposerActions({
    active, sessionKey: key, streaming, images: images ?? [],
    clearImages: () => get().setComposerAttachments(key, null),
    importImageFiles: vi.fn(), supportsImages: true, composerInputRef: { current: null },
  });
  return createElement("div", null,
    createElement("textarea", {
      value: draft,
      onChange: (event: ChangeEvent<HTMLTextAreaElement>) => handleDraftChange(event.currentTarget.value),
    }),
    createElement("button", { onClick: () => submit(draft) }, "Send"),
  );
}

async function type(text: string) {
  const input = container.querySelector("textarea")!;
  await act(async () => {
    const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setValue.call(input, text);
    input.dispatchEvent(new InputEvent("input", { bubbles: true }));
  });
  expect(get().drafts[key]).toBe(text);
}

async function retry() {
  await act(async () => {
    container.querySelector("button")!.click();
    await new Promise<void>(resolve => setTimeout(resolve, 0));
  });
}

function queueEdited(text: string, computerUse: boolean, images: string[]) {
  get().queueMessage("初稿", images, { computerUse }, tab);
  const { id } = current().queue[0];
  get().editQueued(id, text, key, undefined, tab);
  get().finishQueuedEdit(id, true, key, tab);
  return id;
}

async function recover(text: string, computerUse: boolean, images: string[] = []) {
  const id = queueEdited(text, computerUse, images);
  send.mockRejectedValueOnce(historyFailure());
  await get().sendQueuedNow(id, key, tab);
  expect(send).toHaveBeenCalledTimes(1);
  expect(send.mock.calls[0][0]).toMatchObject({
    ...tab, prompt: text, computerUse, imagePaths: images.length ? images : null,
  });
  expect(current().streaming).toBe(false);
  expect(get().drafts[key]).toBe(text);
  expect(get().composerAttachments[key]?.images ?? []).toEqual(images);
  vi.mocked(ipc.computerUseSetActive).mockClear();
  await act(async () => root.render(createElement(Composer)));
}

describe("retrying recovered queued input in the composer", () => {
  it("keeps a saved literal /ccgui-cua prompt ordinary when its argument is edited", async () => {
    await recover("/ccgui-cua 打开计算器", false);
    const text = "/ccgui-cua 只说明操作步骤";
    await type(text);
    await retry();
    expect(send).toHaveBeenCalledTimes(2);
    expect.soft(send.mock.calls[1][0]).toMatchObject({ ...tab, prompt: text, computerUse: false });
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
    expect(current().streaming).toBe(true);
  });

  it.each(["no images", "text first", "images first"] as const)(
    "drops computer use after clearing and re-entering identical input (%s)", async order => {
      const text = "打开计算器";
      const images = order === "no images" ? [] : ["a.png"];
      await recover(text, true, images);
      if (order === "images first") await act(async () => get().setComposerAttachments(key, null));
      await type("");
      if (order === "text first") await act(async () => get().setComposerAttachments(key, null));
      await type(text);
      if (images.length) {
        await act(async () => get().setComposerAttachments(key, { images: [...images], previews: {}, error: null }));
      }
      await retry();
      expect(send).toHaveBeenCalledTimes(2);
      expect.soft(send.mock.calls[1][0]).toMatchObject({
        ...tab, prompt: text, computerUse: false, imagePaths: images.length ? images : null,
      });
      expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
      expect(current().streaming).toBe(true);
    },
  );

  it.each(["both", "images only", "text only", "edited text"] as const)(
    "keeps the remaining input in its original workspace after a pane switch (%s)", async remaining => {
      const images = ["a.png", "b.png"];
      await recover("甲的正文", false, images);
      if (remaining === "images only") await type("");
      if (remaining === "text only") await act(async () => get().setComposerAttachments(key, null));
      if (remaining === "edited text") await type("甲的新正文");
      const text = get().drafts[key];
      const attachments = remaining === "text only" ? [] : images;
      const other = { ...tab, workspacePath: "/tmp/other" };
      await act(async () => set({ openTabs: [tab, other], active: other }));
      await retry();
      expect(send).toHaveBeenCalledTimes(1);
      expect(current().streaming).toBe(false);
      expect(current().queue).toEqual([]);
      expect(get().drafts[key]).toBe(text);
      expect(get().composerAttachments[key]?.images ?? []).toEqual(attachments);
      await act(async () => set({ active: tab }));
      await retry();
      expect(send).toHaveBeenCalledTimes(2);
      expect(send.mock.calls[1][0]).toMatchObject({
        ...tab, prompt: text, imagePaths: attachments.length ? attachments : null, computerUse: false,
      });
    },
  );

  it("requires the original channel to retry a recovered computer-use task", async () => {
    await get().setProvider(tab.engine, "original");
    await recover("打开计算器", true, ["a.png"]);
    expect(send.mock.calls[0][0].providerId).toBe("original");
    await act(async () => {
      get().dismissSessionError(key);
      await get().setProvider(tab.engine, "different");
    });
    expect(current().activeProvider).toBe("different");
    await retry();
    expect.soft(send.mock.calls.map(([request]) => request.providerId)).toEqual(["original"]);
    expect.soft(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
    expect.soft(current().streaming).toBe(false);
    expect.soft(get().actionError || current().error).toBeTruthy();
    expect(get().drafts[key]).toBe("打开计算器");
    expect(get().composerAttachments[key].images).toEqual(["a.png"]);
    await act(async () => get().setProvider(tab.engine, "original"));
    await retry();
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({
      ...tab, providerId: "original", prompt: "打开计算器", imagePaths: ["a.png"], computerUse: true,
    });
  });

  it.each(["launch rejection", "provider error"] as const)(
    "preserves a newer draft and keeps a separate recoverable image after %s", async failure => {
      const id = queueEdited("第一条已修改", false, ["a.png"]);
      const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
      if (failure === "launch rejection") send.mockReturnValueOnce(pending.promise);
      const sending = get().sendQueuedNow(id, key, tab);
      await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
      const { runId } = send.mock.calls[0][0];
      await act(async () => root.render(createElement(Composer)));
      await type("另一条新草稿");
      await act(async () => {
        get().setComposerAttachments(key, { images: ["new.png"], previews: {}, error: null });
        if (failure === "launch rejection") pending.reject(historyFailure());
        await sending;
        if (failure === "provider error") {
          emit([{ ...tab, runId: runId!, seq: 1, kind: "error", data: "CCGUI_CODEX_PROVIDER_CHECK_FAILED" }]);
        }
      });
      expect(send).toHaveBeenCalledTimes(1);
      expect(current().streaming).toBe(false);
      expect(get().drafts[key]).toBe("另一条新草稿");
      expect(get().composerAttachments[key].images).toEqual(["new.png"]);
      const recoverable = [...current().queue.filter(item => item.manualOnly), ...(current().failedQueue ?? [])];
      expect(recoverable).toMatchObject([{
        text: "第一条已修改", images: ["a.png"], source: { workspacePath: WS }, computerUse: false,
      }]);
      const [item] = recoverable;
      await act(async () => {
        if (current().failedQueue?.includes(item)) get().resolveFailedQueueItem(key, item.id, true, tab);
        await get().sendQueuedNow(item.id, key, tab);
      });
      expect(send).toHaveBeenCalledTimes(2);
      expect(send.mock.calls[1][0]).toMatchObject({
        ...tab, prompt: "第一条已修改", imagePaths: ["a.png"], computerUse: false,
      });
      expect(current().messages.filter(row => row.role === "user")).toHaveLength(1);
      expect(get().drafts[key]).toBe("另一条新草稿");
      expect(get().composerAttachments[key].images).toEqual(["new.png"]);
    },
  );
});

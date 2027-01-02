import "./conversation-shell-test-fixture";
import { resetStore, WS } from "./chat-store-test-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { clearSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { ChatConversation } from "./components/ChatConversation";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION } from "./store/stream";

vi.mock("@/lib/platform", async original => ({
  ...(await original<typeof import("@/lib/platform")>()),
  isWeb: false,
}));
vi.mock("./components/MessageTimeline", () => ({ MessageTimeline: () => null }));
vi.mock("./components/RunStatusStrip", () => ({ RunStatusStrip: () => null }));
vi.mock("@/components/application/ai-chat/ai-chat-composer", async original => ({
  ...(await original<typeof import("@/components/application/ai-chat/ai-chat-composer")>()),
  StatusBar: () => null,
}));
vi.mock("./components/use-composer-file-drop", () => ({
  useComposerFileDrop: () => ({ dropRef: { current: null }, isDragOver: false }),
}));

const owner = { engine: "codex", sessionId: "controls", workspacePath: WS };
const peer = { ...owner, workspacePath: "/tmp/other" };
const key = sessionKey(owner.engine, owner.sessionId, WS);
const { getState: get, setState: set } = useChatStore;
const current = () => get().bySession[key];
const send = vi.mocked(ipc.sendMessage);
const original = "查看计算器";
const images = ["owner.png"];
let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.clearAllMocks();
  resetStore();
  await i18n.changeLanguage("zh");
  send.mockReset().mockImplementation(async request => ({
    runId: request.runId!, sessionId: request.sessionId,
  }));
  set({
    active: owner, openTabs: [owner], activeEngine: owner.engine, permission: "auto",
    engines: [{
      id: owner.engine, available: true, enabled: true, supportsImages: true, supportsComputerUse: true,
      permissions: ["auto", "manual", "bypass"],
    }],
    bySession: { [key]: { ...EMPTY_SESSION } }, composerAttachments: {}, sessions: [], actionError: null,
  });
  await get().setProvider(owner.engine, "original");
  get().queueMessage(original, images, { computerUse: true }, owner);
  const { id } = current().queue[0];
  send.mockRejectedValueOnce(Error("CCGUI_CODEX_HISTORY_RECOVERY_FAILED"));
  await get().sendQueuedNow(id, key, owner);
  expect(send).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    ...owner, prompt: original, imagePaths: images, providerId: "original", computerUse: true,
  }));
  get().dismissSessionError(key);
  vi.mocked(ipc.computerUseSetActive).mockClear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root?.unmount());
  clearSelectedBot(WS, owner.sessionId);
  container?.remove();
  vi.unstubAllGlobals();
});

function Pane({ path }: { path: string }) {
  const tab = useChatStore(s => s.openTabs.find(t => t.workspacePath === path)!);
  const engines = useChatStore(s => s.engines);
  return (
    <section data-workspace={path}>
      <ChatConversation
        active={tab} engines={engines} workspaces={[]} startNewChat={vi.fn()} composerInputRef={{ current: null }}
      />
    </section>
  );
}

async function render(split = false) {
  if (split) set({ openTabs: [...get().openTabs, peer], active: peer });
  await act(async () => root.render(<><Pane path={WS} />{split && <Pane path={peer.workspacePath} />}</>));
  const [a, b] = container.querySelectorAll<HTMLElement>("section[data-workspace]");
  return { a, b };
}

function button(pane: HTMLElement, label: string) {
  return [...pane.querySelectorAll("button")].find(node =>
    node.getAttribute("aria-label") === label || node.textContent === label,
  );
}

async function click(pane: HTMLElement, label: string) {
  const control = button(pane, label);
  expect(control, label).toBeDefined();
  expect(control!.disabled).toBe(false);
  await act(async () => {
    control!.click();
    await new Promise<void>(resolve => setTimeout(resolve, 0));
  });
}

async function replaceDraft(pane: HTMLElement, text: string) {
  const editor = pane.querySelector<HTMLElement>(".composer-editable")!;
  await act(async () => {
    editor.textContent = text;
    editor.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText" }));
  });
}

function removeImageButton(pane: HTMLElement) {
  const chip = button(pane, images[0])?.parentElement;
  return chip && button(chip, i18n.t("common.close"));
}

async function changeChannel(provider: string) {
  await act(async () => get().setProvider(owner.engine, provider));
  expect(current().activeProvider).toBe(provider);
}

describe("recovered computer-use controls in the conversation footer", () => {
  it("approves only the displayed channel and sends once on a separate click", async () => {
    const { a } = await render();
    expect(button(a, i18n.t("chat.retryUseProvider"))).toBeUndefined();
    await changeChannel("approved");
    await click(a, i18n.t("chat.send"));
    expect(current().error).toBe(i18n.t("chat.retryOriginalProvider"));
    await click(a, i18n.t("chat.retryUseProvider"));
    expect(current().error).toBeNull();
    expect(button(a, i18n.t("chat.retryUseProvider"))).toBeUndefined();
    expect(current().recoveredInput?.source).toMatchObject({ workspacePath: WS, provider: "approved" });
    await changeChannel("unapproved");
    await click(a, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(1);
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
    expect(get().drafts[key]).toBe(original);
    expect(get().composerAttachments[key].images).toEqual(images);
    await changeChannel("approved");
    expect.soft(a.textContent).not.toContain(i18n.t("chat.retryOriginalProvider"));
    await click(a, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({
      ...owner, prompt: original, providerId: "approved", imagePaths: images, computerUse: true,
    });
    expect(current().streaming).toBe(true);
  });

  it("hides recovery choices in the other workspace and rejects its send even after owner approval", async () => {
    await changeChannel("approved");
    const { a, b } = await render(true);
    for (const label of [i18n.t("chat.retryAsText"), i18n.t("chat.retryUseProvider")]) {
      expect(button(a, label)).toBeDefined();
      expect(button(b, label)).toBeUndefined();
    }
    await click(a, i18n.t("chat.retryUseProvider"));
    const foreignSend = button(b, i18n.t("chat.send"));
    if (foreignSend && !foreignSend.disabled) await click(b, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(1);
    expect(current().queue).toEqual([]);
    expect(current().recoveredInput?.source).toMatchObject({ workspacePath: WS, provider: "approved" });
    expect(get().drafts[key]).toBe(original);
    expect(get().composerAttachments[key].images).toEqual(images);
    await click(a, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({
      ...owner, prompt: original, providerId: "approved", imagePaths: images, computerUse: true,
    });
  });

  it("does not let the peer edit or remove a recovered task before the owner sends it", async () => {
    await changeChannel("approved");
    const { a, b } = await render(true);
    const peerEditor = b.querySelector<HTMLElement>(".composer-editable");
    if (peerEditor?.getAttribute("contenteditable") === "true") await replaceDraft(b, "乙修改的任务");
    await act(async () => removeImageButton(b)?.click());
    expect.soft(get().drafts[key]).toBe(original);
    expect.soft(get().composerAttachments[key]?.images).toEqual(images);
    expect.soft(a.querySelector(".composer-editable")?.textContent).toBe(original);
    expect.soft(button(a, images[0])).toBeDefined();
    await click(a, i18n.t("chat.retryUseProvider"));
    await click(a, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({
      ...owner, prompt: original, providerId: "approved", imagePaths: images, computerUse: true,
    });
  });

  it("converts explicitly to text without approving a channel or parsing a literal command", async () => {
    const { a } = await render();
    await changeChannel("different");
    await click(a, i18n.t("chat.retryAsText"));
    expect(button(a, i18n.t("chat.retryAsText"))).toBeUndefined();
    expect(button(a, i18n.t("chat.retryUseProvider"))).toBeDefined();
    expect(current().recoveredInput?.source?.provider).toBe("original");
    expect(get().composerAttachments[key].images).toEqual(images);
    await act(async () => removeImageButton(a)!.click());
    const literal = "/ccgui-cua 只解释用法";
    await replaceDraft(a, literal);
    expect(get().drafts[key]).toBe(literal);
    await click(a, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(1);
    await click(a, i18n.t("chat.retryUseProvider"));
    await click(a, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({
      ...owner, prompt: literal, providerId: "different", imagePaths: null, computerUse: false,
    });
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
  });

  it("keeps the controls until both the contenteditable and the attachment chip have been cleared", async () => {
    const { a } = await render();
    await changeChannel("different");
    await click(a, i18n.t("chat.send"));
    expect(current().error).toBe(i18n.t("chat.retryOriginalProvider"));
    await replaceDraft(a, "");
    expect(get().drafts[key]).toBe("");
    expect(button(a, i18n.t("chat.retryAsText"))).toBeDefined();
    expect(button(a, i18n.t("chat.retryUseProvider"))).toBeDefined();
    await act(async () => removeImageButton(a)!.click());
    expect(current().recoveredInput).toBeUndefined();
    expect(button(a, i18n.t("chat.retryAsText"))).toBeUndefined();
    expect(button(a, i18n.t("chat.retryUseProvider"))).toBeUndefined();
    expect.soft(a.textContent).not.toContain(i18n.t("chat.retryOriginalProvider"));
    await replaceDraft(a, original);
    expect(get().drafts[key]).toBe(original);
    await click(a, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({
      ...owner, prompt: original, providerId: "different", imagePaths: null, computerUse: false,
    });
    expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(true);
  });

  it("retains the source and task type if a retry with only the image fails again", async () => {
    const { a } = await render();
    await replaceDraft(a, "");
    expect(get().drafts[key]).toBe("");
    send.mockRejectedValueOnce(Error("CCGUI_CODEX_HISTORY_RECOVERY_FAILED"));
    await click(a, i18n.t("chat.send"));
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({
      ...owner, prompt: "", providerId: "original", imagePaths: images, computerUse: true,
    });
    expect(get().composerAttachments[key].images).toEqual(images);
    expect.soft(button(a, i18n.t("chat.retryAsText"))).toBeDefined();
    await changeChannel("unapproved");
    expect.soft(button(a, i18n.t("chat.retryUseProvider"))).toBeDefined();
    await click(a, i18n.t("chat.send"));
    expect(send.mock.calls.map(([request]) => request.providerId)).toEqual(["original", "original"]);
    expect(get().composerAttachments[key].images).toEqual(images);
    expect(current().streaming).toBe(false);
  });

  it("keeps the approved provider while the retry is preparing a built-in assistant", async () => {
    const { a } = await render();
    await changeChannel("approved");
    await click(a, i18n.t("chat.retryUseProvider"));
    const preset = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(preset.promise);
    await act(async () => selectSelectedBot(WS, owner.sessionId, {
      id: "helper", name: "Helper", source: "builtIn", avatar: { type: "emoji", value: "🤖" },
    }));
    try {
      await click(a, i18n.t("chat.send"));
      expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledExactlyOnceWith("helper");
      expect(send).toHaveBeenCalledTimes(1);
      await changeChannel("unapproved");
    } finally {
      await act(async () => {
        preset.resolve({ id: "helper", name: "Helper", icon: "🤖", prompt: "assist", promptHash: "fixed" });
        await preset.promise;
      });
    }
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toMatchObject({
      ...owner, prompt: expect.stringMatching(/^查看计算器/), providerId: "approved", imagePaths: images, computerUse: true,
    });
    expect(current().activeProvider).toBe("unapproved");
  });
});

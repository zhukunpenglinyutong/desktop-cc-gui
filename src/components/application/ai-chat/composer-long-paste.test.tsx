import { act, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { HashRouter } from "react-router-dom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { sessionKey, useChatStore, type ActiveSession } from "@/features/chat/store";
import { useComposerActions } from "@/features/chat/components/use-composer-actions";
import { NO_ATTACHMENT_MOVES, dropComposerState, moveComposerState } from "@/features/chat/store/attachments";
import { canAttachPastedText } from "@/features/chat/store/permissions";
import { EMPTY_SESSION } from "@/features/chat/store/stream";
import { Composer, type ComposerInputHandle } from "./ai-chat-composer";
import { extractText, getCaretOffset, setCaretOffset } from "./file-tags";
import { hasPendingPastedText, pastedTextMention } from "./pasted-text-mention";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const key = "claude/target";
const siblingKey = "claude/sibling";
const path = "\\\\?\\C:\\Data Dir\\pasted-texts\\paste-id.txt";
const mention = '@"C:/Data Dir/pasted-texts/paste-id.txt"';
const original = "你好😀\r\n<div>$&</div>\n".repeat(500);
const plain = original.replace(/\r\n/g, "\n");
const onSubmit = vi.fn();

function DraftComposer({ draftKey, enabled = true, allowPastedTextFiles }: {
  draftKey: string;
  enabled?: boolean;
  allowPastedTextFiles?: boolean;
}) {
  const draft = useChatStore((s) => s.drafts[draftKey]);
  const setDraft = useChatStore((s) => s.setDraft);
  return <Composer
    value={draft}
    onValueChange={(value) => setDraft(draftKey, value)}
    onSubmit={onSubmit}
    pastedTextDraftKey={enabled ? draftKey : undefined}
    allowPastedTextFiles={allowPastedTextFiles}
  />;
}

let container: HTMLDivElement;
let root: Root;
let editable: HTMLDivElement;

async function render(draftKey = key, enabled = true, allowPastedTextFiles?: boolean) {
  await act(async () => root.render(
    <HashRouter><DraftComposer draftKey={draftKey} enabled={enabled} allowPastedTextFiles={allowPastedTextFiles} /></HashRouter>,
  ));
  editable = container.querySelector(".composer-editable")!;
}

async function paste(text: string) {
  const event = new Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(event, "clipboardData", { value: {
    items: [],
    getData: (type: string) => type === "text/plain" ? text : "",
  } });
  await act(async () => editable.dispatchEvent(event));
  expect(event.defaultPrevented).toBe(true);
}

function select(start: number, end: number) {
  editable.focus();
  const range = document.createRange();
  range.setStart(editable.firstChild!, start);
  range.setEnd(editable.firstChild!, end);
  const selection = window.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
}

function undoButton() {
  return [...container.querySelectorAll("button")].find(
    (button) => button.textContent === i18n.t("chat.longPasteUndo"),
  );
}

beforeEach(() => {
  useChatStore.setState({ drafts: {}, composerAttachments: {}, composerAttachmentMoves: NO_ATTACHMENT_MOVES });
  onSubmit.mockClear();
  vi.spyOn(ipc, "savePastedText").mockResolvedValue(path);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

it("replaces the selected text with a Windows file chip and can restore the original in place", async () => {
  useChatStore.getState().setDraft(key, "前ignored后");
  await render();
  select(1, 8);
  await paste(original);

  expect(ipc.savePastedText).toHaveBeenCalledExactlyOnceWith(original);
  expect(extractText(editable)).toBe("前 " + mention + " 后");
  expect(getCaretOffset(editable)).toBe(("前 " + mention + " ").length);
  expect(editable.querySelector(".composer-file-tag")?.getAttribute("data-file-path"))
    .toBe("C:/Data Dir/pasted-texts/paste-id.txt");
  expect(container.querySelector('[role="status"]')?.textContent).toBe(i18n.t("chat.longPasteSaved"));

  await act(async () => undoButton()?.click());
  expect(extractText(editable)).toBe("前" + plain + "后");
  expect(undoButton()).toBeUndefined();
  expect(editable.querySelector("div")).toBeNull();
});

it("counts Unicode characters and converts only pastes above 4,000 characters", async () => {
  const limit = "😀".repeat(4000);
  await render();
  await paste(limit);
  expect(ipc.savePastedText).not.toHaveBeenCalled();
  expect(extractText(editable)).toBe(limit);

  await paste(limit + "汉");
  expect(ipc.savePastedText).toHaveBeenCalledExactlyOnceWith(limit + "汉");
  expect(extractText(editable)).toBe(limit + " " + mention + " ");
});

it("counts CRLF once at the threshold while keeping the original bytes above it", async () => {
  await render();
  const boundary = "x".repeat(3999) + "\r\n";
  await paste(boundary);
  expect(ipc.savePastedText).not.toHaveBeenCalled();
  expect(extractText(editable)).toBe("x".repeat(3999) + "\n");
  await paste(boundary + "x");
  expect(ipc.savePastedText).toHaveBeenCalledExactlyOnceWith(boundary + "x");
});

it("keeps whitespace and oversized UTF-8 payloads inline without saving", async () => {
  await render();
  await paste(" ".repeat(4001));
  expect(ipc.savePastedText).not.toHaveBeenCalled();
  expect(extractText(editable)).toBe(" ".repeat(4001));
  const large = "😀".repeat(524289);
  setCaretOffset(editable, 4001);
  await paste(large);
  expect(ipc.savePastedText).not.toHaveBeenCalled();
  expect(extractText(editable)).toBe(" ".repeat(4001) + large);
});

it("pastes plain text normally without an active local draft", async () => {
  await render(key, false);
  await paste(original);
  expect(ipc.savePastedText).not.toHaveBeenCalled();
  expect(extractText(editable)).toBe(plain);
});

it("keeps a local agy paste inline with default permissions and no directory grant", async () => {
  const active = { engine: "agy", sessionId: "target", workspacePath: "C:/ws" };
  const engine = { id: "agy", available: true, enabled: true, supportsImages: true, permissions: ["auto", "plan", "bypass"], pastedTextFilePermissions: [] };
  const allowed = canAttachPastedText([engine], active, "auto", [{ path: active.workspacePath, remote: false }]);
  await render(sessionKey(active.engine, active.sessionId, active.workspacePath), true, allowed);
  await paste(original);
  expect(ipc.savePastedText).not.toHaveBeenCalled();
  expect(extractText(editable)).toBe(plain);
  expect(undoButton()).toBeUndefined();
});

it("restores text at the original position if saving fails", async () => {
  vi.mocked(ipc.savePastedText).mockRejectedValueOnce(new Error("No disk space"));
  useChatStore.getState().setDraft(key, "a--b");
  await render();
  select(1, 3);
  await paste(original);
  expect(extractText(editable)).toBe("a" + plain + "b");
  expect(undoButton()).toBeUndefined();
});

it("blocks sending a pending chip and settles only the original draft after a tab switch", async () => {
  const writing = Promise.withResolvers<string>();
  vi.mocked(ipc.savePastedText).mockReturnValueOnce(writing.promise);
  useChatStore.setState({ drafts: { [key]: "Target: ", [siblingKey]: "Other draft" } });
  await render();
  select(8, 8);
  await paste(original);
  expect(hasPendingPastedText(extractText(editable))).toBe(true);
  expect(editable.textContent).not.toContain("你好");
  await act(async () => editable.dispatchEvent(new KeyboardEvent("keydown", {
    key: "Enter", bubbles: true, cancelable: true,
  })));
  expect(onSubmit).not.toHaveBeenCalled();

  await render(siblingKey);
  await act(async () => writing.resolve(path));
  expect(extractText(editable)).toBe("Other draft");
  expect(undoButton()).toBeUndefined();

  await render(key);
  expect(extractText(editable)).toBe("Target: " + mention + " ");
  await act(async () => undoButton()?.click());
  expect(extractText(editable)).toBe("Target: " + plain);
});

it("keeps pasted content when a draft gets its native ID while saving", async () => {
  const writing = Promise.withResolvers<string>();
  vi.mocked(ipc.savePastedText).mockReturnValueOnce(writing.promise);
  await render();
  await paste(original);
  const newKey = "claude/new-native-id";
  await act(async () => useChatStore.setState((s) => ({
    ...moveComposerState(s, key, newKey),
    drafts: { [newKey]: s.drafts[key] },
  })));
  await render(newKey);
  await act(async () => writing.resolve(path));

  expect(useChatStore.getState().drafts[key]).toBeUndefined();
  expect(extractText(editable)).toBe(mention + " ");
  expect(undoButton()).toBeDefined();
});

it("discards a pending paste when its session is removed and its draft key is reused", async () => {
  const writing = Promise.withResolvers<string>();
  vi.mocked(ipc.savePastedText).mockReturnValueOnce(writing.promise);
  await render();
  await paste(original);
  const pending = useChatStore.getState().drafts[key];
  await act(async () => useChatStore.setState((s) => ({
    ...dropComposerState(s, [key]),
    drafts: { [key]: pending },
  })));
  const drafts = useChatStore.getState().drafts;
  const attachments = useChatStore.getState().composerAttachments;
  await act(async () => writing.resolve(path));

  expect(useChatStore.getState().drafts).toBe(drafts);
  expect(useChatStore.getState().composerAttachments).toBe(attachments);
  expect(useChatStore.getState().drafts).not.toHaveProperty("null");
});

it("keeps two pastes in clipboard order when the saves finish out of order", async () => {
  const first = Promise.withResolvers<string>();
  const second = Promise.withResolvers<string>();
  vi.mocked(ipc.savePastedText).mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  await render();
  await paste(original);
  setCaretOffset(editable, extractText(editable).length);
  await paste(original + "second");
  await act(async () => second.resolve("C:\\paste-2.txt"));
  await act(async () => first.resolve("C:\\paste-1.txt"));
  expect(extractText(editable)).toBe("@C:/paste-1.txt @C:/paste-2.txt ");
  expect(container.querySelectorAll('[role="status"]')).toHaveLength(2);
});

it("waits for a new IME composition to commit before replacing its neighboring chip", async () => {
  const writing = Promise.withResolvers<string>();
  vi.mocked(ipc.savePastedText).mockReturnValueOnce(writing.promise);
  await render();
  await paste(original);
  await act(async () => editable.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true })));
  await act(async () => writing.resolve(path));
  expect(hasPendingPastedText(extractText(editable))).toBe(true);

  await act(async () => {
    editable.append("输入完成");
    editable.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
  });
  expect(extractText(editable)).toBe(mention + " 输入完成");
});

it.each([
  ["C:\\name.txt", "@C:/name.txt"],
  ["/C:/name.txt", "@C:/name.txt"],
  ["\\\\?\\UNC\\server\\share\\name.txt", "@//server/share/name.txt"],
  ["/home/user@host/name.txt", '@"/home/user@host/name.txt"'],
  ["/home/带 空格/name.txt", '@"/home/带 空格/name.txt"'],
  ["/home/with\\backslash/name.txt", "@/home/with\\backslash/name.txt"],
  ["missing/path.txt", null],
])("normalizes attachment path %s into a usable mention", (path, expected) => {
  expect(pastedTextMention(path)).toBe(expected);
});

it("carries the original paste from its draft through a queued send", async () => {
  const active: ActiveSession = { engine: "claude", sessionId: "tab-a", workspacePath: "C:/ws" };
  const draftKey = sessionKey(active.engine, active.sessionId, active.workspacePath);
  const send = vi.spyOn(ipc, "sendMessage").mockImplementation(async ({ runId }) => ({ runId: runId!, sessionId: active.sessionId }));
  vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });
  useChatStore.setState({ active, openTabs: [active], bySession: { [draftKey]: EMPTY_SESSION } });

  function QueuingComposer() {
    const draft = useChatStore((s) => s.drafts[draftKey]);
    const composerInputRef = useRef<ComposerInputHandle>(null);
    const { submit, handleDraftChange } = useComposerActions({
      active, sessionKey: draftKey, streaming: true, images: [], clearImages: () => {},
      importImageFiles: () => {}, supportsImages: false, composerInputRef,
    });
    return <Composer
      value={draft}
      onValueChange={handleDraftChange}
      onSubmit={submit}
      pastedTextDraftKey={draftKey}
    />;
  }

  await act(async () => root.render(<HashRouter><QueuingComposer /></HashRouter>));
  editable = container.querySelector(".composer-editable")!;
  await paste(original);
  await act(async () => editable.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));

  expect(useChatStore.getState().drafts[draftKey]).toBe("");
  expect(useChatStore.getState().composerAttachments[draftKey]).toBeUndefined();
  const [queued] = useChatStore.getState().bySession[draftKey].queue;
  expect(queued.text).toContain(mention);
  expect(send).not.toHaveBeenCalled();

  await act(async () => {
    await useChatStore.getState().sendQueuedNow(queued.id, draftKey);
    await vi.waitFor(() => expect(send).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      prompt: queued.text,
      pastedTexts: { [mention]: { inserted: mention + " ", original } },
    })));
  });
});

it.each(["ArrowUp", "Tab"])("keeps the original long paste after %s recall and editing surrounding text", async (key) => {
  const active: ActiveSession = { engine: "claude", sessionId: "tab-recall", workspacePath: "C:/ws" };
  const draftKey = sessionKey(active.engine, active.sessionId, active.workspacePath);
  const prefix = "Read this ";
  vi.spyOn(ipc, "sendMessage").mockImplementation(async ({ runId }) => ({ runId: runId!, sessionId: active.sessionId }));
  vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });
  useChatStore.setState({ active, openTabs: [active], bySession: { [draftKey]: EMPTY_SESSION } });

  function QueuingComposer() {
    const draft = useChatStore((s) => s.drafts[draftKey]);
    const composerInputRef = useRef<ComposerInputHandle>(null);
    const { submit, handleDraftChange } = useComposerActions({
      active, sessionKey: draftKey, streaming: true, images: [], clearImages: () => {},
      importImageFiles: () => {}, supportsImages: false, composerInputRef,
    });
    return <Composer
      value={draft}
      onValueChange={handleDraftChange}
      onSubmit={submit}
      pastedTextDraftKey={draftKey}
    />;
  }

  await act(async () => root.render(<HashRouter><QueuingComposer /></HashRouter>));
  editable = container.querySelector(".composer-editable")!;
  if (key === "Tab") {
    await act(async () => useChatStore.getState().setDraft(draftKey, prefix));
    select(prefix.length, prefix.length);
  }
  await paste(original);
  await act(async () => editable.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));
  expect(useChatStore.getState().bySession[draftKey].queue).toHaveLength(1);

  if (key === "Tab") {
    vi.useFakeTimers();
    try {
      await act(async () => {
        editable.append("Read");
        editable.dispatchEvent(new InputEvent("input", { bubbles: true }));
      });
      await act(async () => { await vi.advanceTimersByTimeAsync(100); });
      expect(editable.dataset.completionSuffix).toBe(" this " + mention);
    } finally {
      vi.useRealTimers();
    }
  }
  await act(async () => editable.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })));
  expect(useChatStore.getState().drafts[draftKey]).toContain(mention);
  expect(useChatStore.getState().composerAttachments[draftKey]?.pastedTexts?.[mention]?.original).toBe(original);

  await act(async () => {
    editable.append(" again");
    editable.dispatchEvent(new InputEvent("input", { bubbles: true }));
  });
  expect(useChatStore.getState().drafts[draftKey]).toContain("again");
  expect(useChatStore.getState().composerAttachments[draftKey]?.pastedTexts?.[mention]?.original).toBe(original);

  await act(async () => editable.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));
  const sessionState = useChatStore.getState().bySession[draftKey];
  expect(sessionState.error ?? null).toBeNull();
  expect(sessionState.queue).toHaveLength(2);
  expect(sessionState.queue[1].text).toContain("again");
  if (key === "Tab") expect(sessionState.queue[1].text).toBe(prefix + mention + " again");
  expect(sessionState.queue[1].pastedTexts?.[mention]?.original).toBe(original);
});

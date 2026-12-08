import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { HashRouter } from "react-router-dom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { NO_ATTACHMENT_MOVES, moveComposerState } from "@/features/chat/store/attachments";
import { Composer } from "./ai-chat-composer";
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

function DraftComposer({ draftKey, enabled = true }: { draftKey: string; enabled?: boolean }) {
  const draft = useChatStore((s) => s.drafts[draftKey]);
  const setDraft = useChatStore((s) => s.setDraft);
  return <Composer
    value={draft}
    onValueChange={(value) => setDraft(draftKey, value)}
    onSubmit={onSubmit}
    pastedTextDraftKey={enabled ? draftKey : undefined}
  />;
}

let container: HTMLDivElement;
let root: Root;
let editable: HTMLDivElement;

async function render(draftKey = key, enabled = true) {
  await act(async () => root.render(
    <HashRouter><DraftComposer draftKey={draftKey} enabled={enabled} /></HashRouter>,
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

it("pastes plain text normally without an active local draft", async () => {
  await render(key, false);
  await paste(original);
  expect(ipc.savePastedText).not.toHaveBeenCalled();
  expect(extractText(editable)).toBe(plain);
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

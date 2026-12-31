import { act, useEffect, useRef, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Composer, type ComposerInputHandle } from "@/components/application/ai-chat/ai-chat-composer";
import { extractText, setCaretOffset } from "@/components/application/ai-chat/file-tags";
import { registerPaneComposerRef } from "@/features/chat/split/composer-bridge";
import { useSplitStore } from "@/features/chat/split/store";
import { makeBranch, makePane, SOLO_PANE_ID } from "@/features/chat/split/tree";
import { useChatStore } from "@/features/chat/store";
import { TreeRow, type VisibleNode } from "./FileTreeRow";
import { useFilesStore } from "./store";

// Importing the store subscribes to settings and engine events in every window.
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/transport")>(),
  listen: vi.fn(async () => () => {}),
}));

const a = { engine: "claude", workspacePath: "/ws", sessionId: "a" };
const b = { ...a, sessionId: "b" };
const file: VisibleNode = {
  name: "说明 🙂.md", path: "/ws/说明 🙂.md", depth: 1, isDir: false,
  expanded: false, loading: false, mtimeMs: 0, size: 0,
};
const open = vi.fn();
const toggle = vi.fn();
const focusTab = vi.fn();
const originalChat = useChatStore.getState();
const originalSplit = useSplitStore.getState();
const originalHitTest = Object.getOwnPropertyDescriptor(document, "elementFromPoint");
let host: HTMLDivElement;
let root: Root;
let source: HTMLButtonElement;
let hit: Element | null;

function Pane({ id, enabled = true }: { id: string; enabled?: boolean }) {
  const ref = useRef<ComposerInputHandle>(null);
  const [draft, setDraft] = useState(id === SOLO_PANE_ID ? "" : id + " draft");
  useEffect(() => registerPaneComposerRef(id, ref), [id]);
  return (
    <div data-split-pane={id}>
      <Composer inputRef={ref} value={draft} onValueChange={setDraft}
        workspacePath={enabled ? "/ws" : undefined} disabled={!enabled || !draft} />
    </div>
  );
}

function render(node: VisibleNode | null = file, enabled = true) {
  act(() => root.render(
    <MemoryRouter>
      {node && <TreeRow node={node} selected={false} isRoot={node.depth === 0}
        onToggleDir={toggle} onSelectDir={vi.fn()} onOpenFile={open}
        onContextMenu={vi.fn()} onMention={vi.fn()} mentionLabel="添加到对话" />}
      {useSplitStore.getState().root
        ? <><Pane id="a" /><Pane id="b" enabled={enabled} /></>
        : <Pane id={SOLO_PANE_ID} />}
    </MemoryRouter>,
  ));
  if (node) {
    source = host.querySelector<HTMLButtonElement>("button[title]")!;
    source.setPointerCapture = vi.fn();
    source.hasPointerCapture = vi.fn(() => true);
    source.releasePointerCapture = vi.fn();
  }
}

function box(id: string) {
  return host.querySelector<HTMLElement>(`[data-split-pane="${id}"] [role=textbox]`)!;
}

// jsdom has no layout or pointer capture. Dispatch to the capturing button,
// with elementFromPoint reporting the element under the pointer independently.
function pointer(type: string, x: number, pointerId = 1, pointerType = "mouse", button = 0) {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, clientX: x, button });
  Object.assign(event, { pointerId, pointerType, isPrimary: true });
  act(() => { source.dispatchEvent(event); });
}

function click() {
  act(() => { source.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 })); });
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.clearAllMocks();
  useChatStore.setState({ active: a, focusTab });
  useSplitStore.setState({ root: makeBranch("row", makePane(a, "a"), makePane(b, "b")), focusedPaneId: "a" });
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  Object.defineProperty(document, "elementFromPoint", { configurable: true, value: () => hit });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  if (originalHitTest) Object.defineProperty(document, "elementFromPoint", originalHitTest);
  else Reflect.deleteProperty(document, "elementFromPoint");
  useChatStore.setState(originalChat, true);
  useSplitStore.setState(originalSplit, true);
  vi.unstubAllGlobals();
});

it("opens a file only at a center edge and prioritizes the composer over that edge", () => {
  const openFile = vi.spyOn(useFilesStore.getState(), "openFile").mockResolvedValue(undefined);
  try {
    render();
    host.dataset.fileSplitArea = "";
    host.getBoundingClientRect = () => new DOMRect(0, 0, 800, 600);
    hit = host;
    pointer("pointerdown", 0);
    pointer("pointermove", 790);
    expect(host.dataset.fileDrop).toBe("right");
    pointer("pointermove", 400);
    expect(host.dataset.fileDrop).toBeUndefined();
    pointer("pointerup", 10);
    click();
    expect(host.dataset.fileDrop).toBeUndefined();
    expect(openFile).toHaveBeenCalledWith(file.path, undefined, "left");
    expect(open).not.toHaveBeenCalled();

    hit = box("a");
    pointer("pointerdown", 0);
    pointer("pointermove", 10);
    expect(host.dataset.fileDrop).toBeUndefined();
    pointer("pointerup", 10);
    expect(extractText(box("a"))).toContain(file.path);
    render({ ...file, isDir: true });
    hit = host;
    pointer("pointerdown", 0);
    pointer("pointermove", 790);
    pointer("pointerup", 790);
    expect(openFile).toHaveBeenCalledTimes(1);
  } finally {
    openFile.mockRestore();
  }
});

it("accepts a file in an empty solo composer even when send is disabled", () => {
  useSplitStore.setState({ root: null, focusedPaneId: null });
  render();
  hit = box(SOLO_PANE_ID);
  pointer("pointerdown", 0);
  pointer("pointermove", 4);
  expect(document.querySelector("[data-file-mention-preview]")).toBeNull();
  pointer("pointermove", 5);
  pointer("pointerup", 5);
  click();
  expect(extractText(box(SOLO_PANE_ID))).toBe('@"/ws/说明 🙂.md" ');
  expect(document.activeElement).toBe(box(SOLO_PANE_ID));
  expect(focusTab).not.toHaveBeenCalled();
  expect(open).not.toHaveBeenCalled();
});

it("moves the hint between panes, then inserts once at the target caret without opening the file", () => {
  render();
  box("b").focus();
  setCaretOffset(box("b"), 2);
  hit = box("a");
  pointer("pointerdown", 0);
  pointer("pointermove", 20);
  expect(box("a").closest("[data-file-mention-over]")).toBeTruthy();
  expect(document.querySelector("[data-file-mention-preview]")?.textContent).toContain(file.name);
  hit = box("b");
  pointer("pointermove", 40);
  expect(box("a").closest("[data-file-mention-over]")).toBeNull();
  expect(box("b").closest("[data-file-mention-over]")).toBeTruthy();
  expect(focusTab).not.toHaveBeenCalled();
  pointer("pointerup", 40, 2);
  expect(extractText(box("b"))).toBe("b draft");
  pointer("pointerup", 40);
  pointer("pointerup", 40);
  click();
  expect(focusTab).toHaveBeenCalledExactlyOnceWith("claude", "b", "/ws");
  expect(extractText(box("a"))).toBe("a draft");
  expect(extractText(box("b"))).toBe('b @"/ws/说明 🙂.md" draft');
  expect(box("b").querySelectorAll(".composer-file-tag")).toHaveLength(1);
  expect(document.activeElement).toBe(box("b"));
  expect(source.releasePointerCapture).toHaveBeenCalledExactlyOnceWith(1);
  expect(open).not.toHaveBeenCalled();
  expect(document.querySelector("[data-file-mention-over]")).toBeNull();
});

it.each([
  { ...file, name: "a/b", path: "/ws/a/b", isDir: true, compactPaths: ["/ws/a", "/ws/a/b"] },
  { ...file, name: "ws", path: "/ws", isDir: true, depth: 0 },
  { ...file, name: "photo.png", path: "C:\\ws\\photo.png" },
])("uses the row path for $name and rechecks the release position", node => {
  render(node);
  hit = box("b");
  pointer("pointerdown", 0);
  pointer("pointermove", 30);
  hit = box("a");
  pointer("pointerup", 35);
  click();
  const path = node.isDir ? node.path : "/C:/ws/photo.png";
  expect(extractText(box("a"))).toContain(`@${path} `);
  expect(extractText(box("b"))).toBe("b draft");
  expect(toggle).not.toHaveBeenCalled();
  expect(open).not.toHaveBeenCalled();
});

it.each(["outside", "disabled", "pointercancel", "lostpointercapture", "Escape", "blur", "unmount"])(
  "cleans up on %s without inserting, opening or swallowing the next click", reason => {
    render();
    hit = box("b");
    pointer("pointerdown", 0);
    pointer("pointermove", 30);
    expect(document.querySelector("[data-file-mention-over]")).toBeTruthy();
    if (reason === "outside") hit = host;
    else if (reason === "disabled") render(file, false);
    else if (reason === "unmount") render(null);
    else if (reason === "Escape") window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    else if (reason === "blur") window.dispatchEvent(new Event("blur"));
    else pointer(reason, 30);
    pointer("pointerup", 30);
    click();
    expect(document.querySelector("[data-file-mention-over], [data-file-mention-preview]")).toBeNull();
    expect(extractText(box("b"))).toBe("b draft");
    expect(focusTab).not.toHaveBeenCalled();
    expect(open).not.toHaveBeenCalled();
    render();
    pointer("pointerdown", 0);
    pointer("pointermove", 2);
    pointer("pointerup", 2);
    click();
    expect(open).toHaveBeenCalledExactlyOnceWith(file.path);
  },
);

it("leaves touch scrolling and right click alone", () => {
  render();
  hit = box("b");
  pointer("pointerdown", 0, 1, "touch");
  pointer("pointermove", 20, 1, "touch");
  pointer("pointerup", 20, 1, "touch");
  pointer("pointerdown", 0, 1, "mouse", 2);
  pointer("pointermove", 20);
  pointer("pointerup", 20);
  expect(source.setPointerCapture).not.toHaveBeenCalled();
  expect(extractText(box("b"))).toBe("b draft");
});

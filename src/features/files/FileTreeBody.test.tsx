import { act, createRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import type { Virtualizer } from "@tanstack/react-virtual";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { useChatStore } from "@/features/chat/store";
import { FileTreeBody } from "./FileTreeBody";
import type { VisibleNode } from "./FileTreeRow";
import { useFilesStore } from "./store";

vi.mock("@/lib/transport", () => ({
  isWeb: false,
  invoke: vi.fn(async (command: string) => { throw new Error(`Unexpected IPC: ${command}`); }),
  listen: vi.fn(async () => () => {}),
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const rootNode: VisibleNode = {
  name: "workspace", path: "/workspace", isDir: true, depth: 0,
  size: 0, mtimeMs: 0, expanded: true, loading: false,
};
const visible: VisibleNode[] = [rootNode, ...Array.from({ length: 100 }, (_, index) => ({
  ...rootNode, name: `file-${index}.ts`, path: `/workspace/file-${index}.ts`,
  isDir: false, depth: 1, expanded: false,
}))];
const originalFilesState = useFilesStore.getState();
const originalChatState = useChatStore.getState();
const refreshTree = vi.fn(async () => {});
const toggleCompactDir = vi.fn(async () => {});
const expandLoadedDirs = vi.fn();
const collapseAllDirs = vi.fn();
const selectPath = vi.fn();
const requestMention = vi.fn();
const onContextMenu = vi.fn();
const measureElement = vi.fn();
let container: HTMLDivElement;
let reactRoot: Root;

beforeEach(() => {
  vi.clearAllMocks();
  useFilesStore.setState({
    root: rootNode.path, selectedPath: null, dirErrors: {}, loadingDirs: {},
    refreshing: false, refreshTree, toggleCompactDir, selectPath, expandLoadedDirs, collapseAllDirs,
  });
  useChatStore.setState({ requestMention });
  container = document.createElement("div");
  document.body.appendChild(container);
  reactRoot = createRoot(container);
});

afterEach(() => {
  act(() => reactRoot.unmount());
  container.remove();
  useFilesStore.setState(originalFilesState, true);
  useChatStore.setState(originalChatState, true);
});

function render(nodes = visible, indexes = [90, 91]) {
  // jsdom has no layout; only the virtual window is supplied. The body,
  // root controls, and their store/chat event handlers are real components.
  const virtualizer = {
    getTotalSize: () => Math.max(0, nodes.length - 1) * 28,
    getVirtualItems: () => indexes.map((index) => ({ index, start: index * 28 })),
    measureElement,
  } as unknown as Virtualizer<HTMLDivElement, Element>;
  const parentRef = createRef<HTMLDivElement>();
  act(() => reactRoot.render(
    <FileTreeBody virtualizer={virtualizer} visible={nodes} parentRef={parentRef} onContextMenu={onContextMenu} />,
  ));
  return parentRef.current!;
}

function rootButton() {
  return container.querySelector<HTMLButtonElement>('button[title="/workspace"]')!;
}

it("keeps one interactive root outside a virtual window far down the tree", () => {
  const scroller = render();
  expect(container.querySelectorAll('button[title="/workspace"]')).toHaveLength(1);
  expect(scroller.contains(rootButton())).toBe(false);
  expect(container.querySelector('button[title="/workspace/file-90.ts"]')).not.toBeNull();
  act(() => rootButton().click());
  expect(selectPath).toHaveBeenCalledWith(rootNode.path);
  expect(toggleCompactDir).toHaveBeenCalledWith([rootNode.path]);
  act(() => rootButton().dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })));
  expect(onContextMenu.mock.calls[0][1]).toBe(rootNode);
  act(() => container.querySelector<HTMLButtonElement>('button[aria-label="刷新"]')!.click());
  expect(refreshTree).toHaveBeenCalledTimes(1);
  const mentionButton = rootButton().parentElement!.querySelector<HTMLButtonElement>('button[aria-label="添加到对话"]');
  expect(mentionButton).not.toBeNull();
  act(() => mentionButton!.click());
  expect(requestMention).toHaveBeenCalledWith(rootNode.path);
});

it("keeps bulk expand and collapse available without toggling the root", () => {
  render();
  act(() => {
    container.querySelector<HTMLButtonElement>('button[aria-keyshortcuts="Alt+Shift+ArrowRight"]')!.click();
    container.querySelector<HTMLButtonElement>('button[aria-keyshortcuts="Alt+Shift+ArrowLeft"]')!.click();
  });
  expect(expandLoadedDirs).toHaveBeenCalledTimes(1);
  expect(collapseAllDirs).toHaveBeenCalledTimes(1);
  expect(toggleCompactDir).not.toHaveBeenCalled();
});

it("starts the first child at zero in its own scroller without reserving another root row", () => {
  const scroller = render(visible, [0, 1]);
  expect(container.querySelectorAll('button[title="/workspace"]')).toHaveLength(1);
  const firstChild = scroller.querySelector<HTMLElement>('[data-index="0"]')!;
  expect(firstChild.style.transform).toBe("translateY(0px)");
  expect(firstChild.querySelector('button[title="/workspace/file-0.ts"]')).not.toBeNull();
  expect(scroller.firstElementChild!.getAttribute("style")).toContain("height: 2800px");
  expect(measureElement).toHaveBeenCalledWith(firstChild);
});

it.each(["loading", "error", "empty"] as const)("keeps the root accessible in the %s state", (state) => {
  useFilesStore.setState({
    loadingDirs: state === "loading" ? { [rootNode.path]: true } : {},
    dirErrors: state === "error" ? { [rootNode.path]: "Permission denied" } : {},
  });
  render([{ ...rootNode, loading: state === "loading" }], []);
  expect(container.querySelectorAll('button[title="/workspace"]')).toHaveLength(1);
  if (state === "error") expect(container.textContent).toContain("Permission denied");
  if (state === "loading") expect(container.textContent).toContain("加载中");
  act(() => rootButton().click());
  expect(toggleCompactDir).toHaveBeenCalledWith([rootNode.path]);
  act(() => container.querySelector<HTMLButtonElement>('button[aria-label="刷新"]')!.click());
  expect(refreshTree).toHaveBeenCalledTimes(1);
});

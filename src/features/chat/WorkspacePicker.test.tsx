import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { WorkspacePicker } from "./WorkspacePicker";

const platform = vi.hoisted(() => ({ isWeb: false }));
vi.mock("@/lib/platform", () => platform);
const groups = [
  { id: null, name: "", repos: [{ id: "a", label: "api", path: "/a/api", threads: [] }] },
  { id: "prod", name: "线上服务器", repos: [{
    id: "b", label: "api", path: "/b/api", threads: [],
    worktrees: [{ id: "child", label: "hotfix", path: "/b/fix", threads: [] }],
  }] },
  { id: "empty", name: "12313", repos: [] },
];
let root: Root;
let host: HTMLDivElement;
const onSelect = vi.fn();
const onClose = vi.fn();
const onGroupAction = vi.fn();

function render(groupId: string | null = null) {
  root.render(<WorkspacePicker groupId={groupId} sections={groups} repos={[]}
    onSelect={onSelect} onClose={onClose} onGroupAction={onGroupAction} />);
}
function search(value: string) {
  const input = host.querySelector("input")!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  return input;
}
beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  platform.isWeb = false;
  vi.clearAllMocks();
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

it("保留同名项目和 worktree，按组或路径过滤，中文输入法确认不误开会话", async () => {
  await act(async () => render());
  expect(host.textContent).toContain("/a/api");
  expect(host.textContent).toContain("/b/api");
  // An empty query has no explicit destination. Enter must not reuse row 1.
  act(() => host.querySelector("input")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })));
  expect(onSelect).not.toHaveBeenCalled();
  search("线上");
  expect(host.textContent).not.toContain("/a/api");
  expect(host.textContent).toContain("hotfix");
  const input = search("/B/API");
  expect(host.textContent).not.toContain("hotfix");
  expect(host.textContent).not.toContain(i18n.t("chat.addAndStart"));
  act(() => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, isComposing: true })));
  expect(onSelect).not.toHaveBeenCalled();
  act(() => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })));
  expect(onSelect).toHaveBeenCalledExactlyOnceWith("b");
  search("12313");
  const add = [...host.querySelectorAll("button")].find(b => b.textContent?.includes(i18n.t("chat.addAndStart")));
  act(() => add!.click());
  expect(onGroupAction).toHaveBeenCalledExactlyOnceWith("empty", "newSession");
});

it("分组右键选择页不能搜到其他组，Escape 返回原视图", async () => {
  await act(async () => render("prod"));
  expect(host.textContent).not.toContain("/a/api");
  const input = search("12313");
  expect(host.textContent).toContain(i18n.t("chat.noWorkspaceMatch"));
  act(() => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
  expect(onClose).toHaveBeenCalledOnce();
  expect(onSelect).not.toHaveBeenCalled();
});

it("WebKit 在 compositionend 后发来的 229 不触发确认或退出", async () => {
  await act(async () => render());
  const input = search("线上");
  const imeKey = (key: string) => act(() => {
    input.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    input.dispatchEvent(new KeyboardEvent("keydown", { key, keyCode: 229, bubbles: true }));
  });
  imeKey("Enter");
  expect(onSelect).not.toHaveBeenCalled();
  search("12313");
  imeKey("Enter");
  imeKey("Escape");
  expect(onGroupAction).not.toHaveBeenCalled();
  expect(onClose).not.toHaveBeenCalled();
  act(() => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })));
  expect(onGroupAction).toHaveBeenCalledExactlyOnceWith("empty", "newSession");
});

it("搜索框仍向全局快捷键分发器传递关闭页签按键", async () => {
  await act(async () => render());
  const keydown = vi.fn();
  window.addEventListener("keydown", keydown);
  try {
    const input = search("api");
    act(() => input.dispatchEvent(new KeyboardEvent("keydown", { key: "w", ctrlKey: true, bubbles: true })));
    expect(keydown).toHaveBeenCalledOnce();
  } finally {
    window.removeEventListener("keydown", keydown);
  }
});

it("网页端保留已有工作区，不显示本地目录操作", async () => {
  platform.isWeb = true;
  await act(async () => render());
  expect(host.textContent).toContain("12313");
  expect(host.textContent).not.toContain(i18n.t("chat.addAndStart"));
  act(() => host.querySelector<HTMLButtonElement>('button[title="/b/fix"]')!.click());
  expect(onSelect).toHaveBeenCalledExactlyOnceWith("child");
});

import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { useChatStore } from "@/features/chat/store";
import i18n from "@/lib/i18n";
import { WorkspacesSection } from "./WorkspacesSection";

it("工作区设置中新建分组可失焦或点击创建，重命名失焦仍取消", async () => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  const original = useChatStore.getState();
  const createWorkspaceGroup = vi.fn(async () => null);
  const renameWorkspaceGroup = vi.fn(async () => true);
  const container = document.createElement("div");
  document.body.append(container);
  const root = createRoot(container);
  const button = (label: string) => [...container.querySelectorAll("button")].find(
    b => b.textContent === label || b.getAttribute("aria-label") === label,
  )!;
  async function edit(action: string, name: string) {
    await act(async () => button(action).click());
    const input = container.querySelector("input")!;
    await act(async () => {
      input.focus();
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, name);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    return input;
  }
  try {
    useChatStore.setState({
      workspaceGroups: [{ id: "a", name: "已有", sortOrder: 0 }],
      createWorkspaceGroup, renameWorkspaceGroup,
    });
    await act(async () => root.render(<WorkspacesSection />));
    const first = await edit(i18n.t("settings.addGroup"), "开发");
    await act(async () => first.blur());
    expect(createWorkspaceGroup).toHaveBeenCalledExactlyOnceWith("开发");
    expect(first.isConnected).toBe(false);

    const second = await edit(i18n.t("settings.addGroup"), "测试");
    await act(async () => {
      button(i18n.t("common.create")).click();
      second.blur();
    });
    expect(createWorkspaceGroup.mock.calls).toEqual([["开发"], ["测试"]]);

    const rename = await edit(i18n.t("settings.renameGroup"), "更名");
    await act(async () => rename.blur());
    expect(renameWorkspaceGroup).not.toHaveBeenCalled();
    expect(rename.isConnected).toBe(false);
    expect(container.textContent).toContain("已有");
  } finally {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState(original, true);
  }
});

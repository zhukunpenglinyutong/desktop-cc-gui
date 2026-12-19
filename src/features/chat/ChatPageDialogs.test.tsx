import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc, type AppSettings } from "@/lib/ipc";
import { ChatPageDialogs } from "./ChatPageDialogs";
import { useChatStore } from "./store";

vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  isWeb: false,
  invoke: vi.fn(async () => null),
  listen: vi.fn(async () => () => {}),
}));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

let saved: Pick<AppSettings, "archivedWorkspaces" | "workspaceAliases">;
beforeEach(() => {
  saved = { archivedWorkspaces: ["old", "child1"], workspaceAliases: { old: "alias" } };
  vi.spyOn(ipc, "getAppSettings").mockImplementation(async () => structuredClone(saved) as AppSettings);
  vi.spyOn(ipc, "updateAppSettings").mockImplementation(async (settings) => {
    saved = structuredClone(settings);
  });
  useChatStore.setState({
    workspaces: ["parent", "child1", "child2"].map((id, sortOrder) => ({
      id, path: "/" + id, name: id, sortOrder, lastOpenedAt: null, groupId: null,
      ...(sortOrder ? { kind: "worktree" as const, parentId: "parent" } : {}),
    })),
    archivedWorkspaces: [...saved.archivedWorkspaces],
    actionError: null,
  });
});

afterEach(() => vi.restoreAllMocks());

it.each([true, false])("归档父工作区的确认框只在确认时写入一次完整清单（确认=%s）", async (confirm) => {
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const close = vi.fn();
  try {
    await act(async () => root.render(
      <ChatPageDialogs dialog={{ kind: "archiveWorkspace", workspaceId: "parent" }} onClose={close} composerInputRef={{ current: null }} />,
    ));
    const label = i18n.t(confirm ? "worktree.cascadeArchiveConfirm" : "common.cancel");
    const button = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
      .find((el) => el.textContent === label);
    await act(async () => button!.click());
    expect(close).toHaveBeenCalledTimes(1);
    expect(ipc.updateAppSettings).toHaveBeenCalledTimes(confirm ? 1 : 0);
    const expected = confirm ? ["child1", "child2", "old", "parent"] : ["child1", "old"];
    expect([...(await ipc.getAppSettings()).archivedWorkspaces].sort()).toEqual(expected);
    expect([...useChatStore.getState().archivedWorkspaces].sort()).toEqual(expected);
    expect(saved.workspaceAliases).toEqual({ old: "alias" });
  } finally {
    act(() => root.unmount());
    host.remove();
  }
});

it("归档与取消归档交错时按操作顺序保存，避免旧清单覆盖新写入", async () => {
  const { setWorkspaceArchived } = useChatStore.getState();
  const gate = Promise.withResolvers<void>();
  vi.mocked(ipc.updateAppSettings).mockImplementationOnce(async (settings) => {
    await gate.promise;
    saved = settings;
  });
  const first = setWorkspaceArchived("parent", true);
  const second = setWorkspaceArchived("old", false);
  await vi.waitFor(() => expect(ipc.updateAppSettings).toHaveBeenCalled());
  gate.resolve();
  await Promise.all([first, second]);
  expect(saved.archivedWorkspaces).toEqual(["child1", "parent"]);
  expect(useChatStore.getState().archivedWorkspaces).toEqual(saved.archivedWorkspaces);
});

it("保存失败保留原列表并显示错误，随后可重试", async () => {
  const { setWorkspaceArchived } = useChatStore.getState();
  vi.mocked(ipc.updateAppSettings).mockRejectedValueOnce(new Error("disk full"));
  await setWorkspaceArchived("parent", true);
  expect(useChatStore.getState().archivedWorkspaces).toEqual(saved.archivedWorkspaces);
  expect(useChatStore.getState().actionError).toContain("disk full");
  await setWorkspaceArchived("parent", true);
  expect(saved.archivedWorkspaces).toEqual(["old", "child1", "parent"]);
  expect(useChatStore.getState().actionError).toBeNull();
});

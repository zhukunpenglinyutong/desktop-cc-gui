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

it.each([
  { remote: false, customTitle: null, hint: "chat.renameCodexSessionHint", canClear: false },
  { remote: false, customTitle: "本地名称", hint: "chat.renameCodexSessionOverrideHint", canClear: true },
  { remote: true, customTitle: "远程名称", hint: "chat.renameRemoteCodexSession", canClear: false },
])("Codex 仅在本地允许改名和清空自定义名称（remote=$remote，customTitle=$customTitle）", async ({ remote, customTitle, hint, canClear }) => {
  const session = {
    engine: "codex", sessionId: "session", workspacePath: "/ws", filePath: "/ws/rollout.jsonl",
    fileSize: 1, fileMtimeMs: 1, title: "原名", customTitle, remote, preview: "",
    createdAt: null, updatedAt: null, messageCount: 1, pinned: false,
  };
  const rename = vi.spyOn(useChatStore.getState(), "renameSession").mockResolvedValue(undefined);
  const root = createRoot(document.createElement("div"));
  const close = vi.fn();
  try {
    await act(async () => root.render(
      <ChatPageDialogs dialog={{ kind: "rename", session }} onClose={close} />,
    ));
    const dialog = document.querySelector('[role="dialog"]')!;
    expect(dialog.getAttribute("aria-label")).toBe(i18n.t("chat.renameSession"));
    expect(dialog.textContent).toContain(i18n.t(hint));
    expect(dialog.textContent).toContain("Codex CLI");
    if (remote) {
      expect(dialog.querySelector("form, input")).toBeNull();
      const buttons = dialog.querySelectorAll("button");
      expect(buttons).toHaveLength(1);
      expect(buttons[0].textContent).toBe(i18n.t("common.close"));
      await act(async () => buttons[0].click());
      expect(close).toHaveBeenCalledTimes(1);
      expect(rename).not.toHaveBeenCalled();
      return;
    }
    const input = dialog.querySelector("input")!;
    expect(input.value).toBe(customTitle ?? session.title);
    expect(document.activeElement).toBe(input);
    expect([input.selectionStart, input.selectionEnd]).toEqual([0, input.value.length]);
    const edit = (text: string) => act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    edit("   ");
    const confirm = dialog.querySelector<HTMLButtonElement>('button[type="submit"]')!;
    expect(confirm.disabled).toBe(!canClear);
    await act(async () => confirm.click());
    if (canClear) expect(rename).toHaveBeenCalledWith("codex", "session", "");
    else expect(rename).not.toHaveBeenCalled();
    expect(close).toHaveBeenCalledTimes(canClear ? 1 : 0);
    if (!canClear) {
      edit("  新名称🙂  ");
      await act(async () => confirm.click());
      expect(rename).toHaveBeenCalledWith("codex", "session", "新名称🙂");
      expect(close).toHaveBeenCalledTimes(1);
    }
  } finally {
    act(() => root.unmount());
  }
});

it.each([true, false])("归档父工作区的确认框只在确认时写入一次完整清单（确认=%s）", async (confirm) => {
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const close = vi.fn();
  try {
    await act(async () => root.render(
      <ChatPageDialogs dialog={{ kind: "archiveWorkspace", workspaceId: "parent" }} onClose={close} />,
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

it("refuses a stale delete confirmation if a remote row was replaced by a local transcript", async () => {
  const session = {
    engine: "codex", sessionId: "reused", workspacePath: "/external", filePath: "",
    fileSize: 1, fileMtimeMs: 1, title: "远程", customTitle: null, remote: true,
    remotePath: "/remote.jsonl", preview: "", createdAt: null, updatedAt: null,
    messageCount: 1, pinned: false,
  };
  const deleteLocal = vi.spyOn(ipc, "deleteSession").mockResolvedValue(undefined);
  const deleteRemote = vi.spyOn(ipc, "deleteRemoteSession").mockResolvedValue(undefined);
  const root = createRoot(document.createElement("div"));
  const original = useChatStore.getState().sessions;
  try {
    useChatStore.setState({ sessions: [session] });
    await act(async () => root.render(
      <ChatPageDialogs dialog={{ kind: "delete", session }} onClose={vi.fn()} />,
    ));
    const replaced = { ...session, remote: false, remotePath: undefined, workspacePath: "/local" };
    await act(async () => useChatStore.setState({ sessions: [replaced] }));
    const confirm = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
      .find((button) => button.textContent === i18n.t("common.confirm"));
    expect(confirm).toBeDefined();
    await act(async () => confirm!.click());
    expect(deleteLocal).not.toHaveBeenCalled();
    expect(deleteRemote).not.toHaveBeenCalled();
    expect(useChatStore.getState().sessions).toEqual([replaced]);
    expect(useChatStore.getState().actionError).toBeTruthy();
  } finally {
    await act(async () => root.unmount());
    useChatStore.setState({ sessions: original });
  }
});

it("确认后才删除分组，保留工作区和会话", async () => {
  const groups = [{ id: "g", name: "线上服务器", sortOrder: 0 }];
  const workspaces = useChatStore.getState().workspaces.map(w => w.id === "parent" ? { ...w, groupId: "g" } : w);
  Object.assign(saved, { workspaceGroups: groups });
  useChatStore.setState({ workspaceGroups: groups, workspaces });
  const ungroup = vi.spyOn(ipc, "setWorkspaceGroup").mockResolvedValue(undefined);
  const { sessions, openTabs } = useChatStore.getState();
  const root = createRoot(document.createElement("div"));
  const close = vi.fn();
  const prompt = () => <ChatPageDialogs dialog={{ kind: "workspaceGroup", groupId: "g", action: "delete" }} onClose={close} />;
  const click = (label: string) => act(async () => {
    const button = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
      .find(b => b.textContent === label);
    button!.click();
  });
  try {
    await act(async () => root.render(prompt()));
    expect(document.querySelector('[role="dialog"]')!.textContent).toContain(groups[0].name);
    await click(i18n.t("common.cancel"));
    expect(close).toHaveBeenCalledOnce();
    expect(ungroup).not.toHaveBeenCalled();
    expect(ipc.updateAppSettings).not.toHaveBeenCalled();
    await act(async () => root.render(null));
    await act(async () => root.render(prompt()));
    await click(i18n.t("chat.deleteGroup"));
    expect(ungroup).toHaveBeenCalledExactlyOnceWith("parent", null);
    const current = useChatStore.getState();
    expect(current.workspaceGroups).toEqual([]);
    expect(current.workspaces).toEqual(workspaces.map(w => ({ ...w, groupId: null })));
    expect(current.sessions).toBe(sessions);
    expect(current.openTabs).toBe(openTabs);
  } finally {
    act(() => root.unmount());
  }
});

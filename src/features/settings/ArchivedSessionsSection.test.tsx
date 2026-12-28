import { rememberCodexPermission, restoreCodexPermission, forgetCodexPermissions } from "@/features/chat/store/permissions";
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { ArchivedSessionsSection } from "./ArchivedSessionsSection";

const events = vi.hoisted(() => ({
  changed: () => {},
  off: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    listArchivedSessions: vi.fn(),
    restoreSession: vi.fn(),
    deleteSession: vi.fn(),
    deleteRemoteSession: vi.fn(),
  },
}));
vi.mock("@/lib/events", () => ({
  listenSessionsChanged: async (listener: () => void) => {
    events.changed = listener;
    return events.off;
  },
}));
vi.mock("@/features/chat/store", () => ({
  useChatStore: () => [{ path: "/home/w", name: "当前工作区" }],
}));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: "zh-CN" } }),
}));
vi.mock("@/components/foundations/icons/engine-icon", () => ({ EngineIcon: () => null }));
vi.mock("@/components/application/settings/settings-rows", () => ({
  SettingsCard: ({ children }: { children: ReactNode }) => <div>{children}</div>,
  SettingsSectionLabel: ({ children }: { children: ReactNode }) => <h3>{children}</h3>,
}));
vi.mock("@/components/base/buttons/button", () => ({
  Button: ({ children, onClick, disabled }: React.ButtonHTMLAttributes<HTMLButtonElement>) =>
    <button onClick={onClick} disabled={disabled}>{children}</button>,
}));
vi.mock("@/components/base/select/select", () => ({
  Select: ({ children, selectedKey, onSelectionChange }: {
    children: ReactNode; selectedKey: string; onSelectionChange: (key: string) => void;
  }) => (
    <select value={selectedKey} onChange={event => onSelectionChange(event.target.value)}>
      {children}
    </select>
  ),
  SelectItem: ({ children, id }: { children: ReactNode; id: string }) =>
    <option value={id}>{children}</option>,
}));
vi.mock("@/components/dialogs", () => ({
  ConfirmDialog: ({ onCancel, onConfirm }: { onCancel: () => void; onConfirm: () => void }) => (
    <div role="dialog">
      <button onClick={onCancel}>cancel</button>
      <button onClick={onConfirm}>confirm</button>
    </div>
  ),
}));

const local: SessionMeta = {
  engine: "codex", sessionId: "local", workspacePath: "/home/w",
  title: "本地历史", filePath: "/history", fileSize: 10, fileMtimeMs: 1,
  preview: "", createdAt: 1, updatedAt: 2, messageCount: 2, pinned: false, customTitle: null,
};
const remote: SessionMeta = {
  ...local, sessionId: "remote", workspacePath: "/home/remote", remote: true,
  title: "远程历史", remotePath: "/remote/history",
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.clearAllMocks();
  vi.mocked(ipc.listArchivedSessions).mockResolvedValue([local, remote]);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  expect(events.off).toHaveBeenCalledTimes(1);
});

async function render() {
  await act(async () => root.render(<ArchivedSessionsSection />));
}

async function click(label: string, index = 0) {
  const matches = [...container.querySelectorAll("button")].filter(button => button.textContent === label);
  await act(async () => matches[index].click());
}

it("keeps a newer archive notification when the initial list arrives late", async () => {
  const start = Promise.withResolvers<SessionMeta[]>();
  vi.mocked(ipc.listArchivedSessions).mockReturnValueOnce(start.promise).mockResolvedValueOnce([remote]);
  await render();
  await act(async () => events.changed());
  expect(container.textContent).toContain(remote.title);
  await act(async () => start.resolve([local]));
  expect(container.textContent).toContain(remote.title);
  expect(container.textContent).not.toContain(local.title);
});

it("retains the filtered row on restore failure and permits a later retry", async () => {
  await render();
  const filter = container.querySelector("select")!;
  expect([...filter.options].map(row => row.textContent)).toEqual([
    "settings.archivedAllWorkspaces", "当前工作区", "remote",
  ]);
  await act(async () => {
    filter.value = remote.workspacePath;
    filter.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(container.textContent).not.toContain(local.title);
  vi.mocked(ipc.restoreSession).mockRejectedValueOnce(new Error("retry"));
  await click("settings.restoreSession");
  expect(container.querySelector("[role=alert]")?.textContent).toContain("retry");
  expect(container.textContent).toContain(remote.title);
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([local]);
  await click("settings.restoreSession");
  expect(ipc.restoreSession).toHaveBeenCalledWith(remote.engine, remote.sessionId);
  expect(container.querySelector("[role=alert]")).toBeNull();
  expect(container.textContent).not.toContain(remote.title);
});

it.each([local, remote])("only deletes $sessionId after confirmation", async session => {
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([session]);
  await render();
  await click("common.delete");
  await click("cancel");
  expect(ipc.deleteSession).not.toHaveBeenCalled();
  expect(ipc.deleteRemoteSession).not.toHaveBeenCalled();
  expect(ipc.restoreSession).not.toHaveBeenCalled();
  await click("common.delete");
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([]);
  await click("confirm");
  expect(container.textContent).toContain("settings.archivedEmpty");
  if (session.remote) {
    expect(ipc.deleteSession).not.toHaveBeenCalled();
    expect(ipc.deleteRemoteSession).toHaveBeenCalledWith(
      session.workspacePath, session.engine, session.sessionId, session.remotePath,
    );
    expect(ipc.deleteRemoteSession).toHaveBeenCalledBefore(vi.mocked(ipc.restoreSession));
    expect(ipc.restoreSession).toHaveBeenCalledWith(session.engine, session.sessionId);
  } else {
    expect(ipc.deleteSession).toHaveBeenCalledWith(session.engine, session.sessionId);
    expect(ipc.deleteRemoteSession).not.toHaveBeenCalled();
    expect(ipc.restoreSession).not.toHaveBeenCalled();
  }
});

it.each([
  [local, []],
  [remote, []],
  [remote, [{ ...remote, remotePath: "/other/history" }]],
  [local, [{ ...local, workspacePath: "/changed" }]],
] as const)("dismisses the stale confirmation when %j is restored or rerouted", async (target, next) => {
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([target]).mockResolvedValueOnce([...next]);
  await render();
  await click("common.delete");
  expect(container.querySelector("[role=dialog]")).not.toBeNull();
  await act(async () => events.changed());
  expect(container.querySelector("[role=dialog]")).toBeNull();
  await act(async () => events.changed());
  expect(container.querySelector("[role=dialog]")).toBeNull();
  expect(ipc.deleteSession).not.toHaveBeenCalled();
  expect(ipc.deleteRemoteSession).not.toHaveBeenCalled();
});

it("keeps the confirmation on an unrelated archive notification", async () => {
  await render();
  await click("common.delete");
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([{ ...local }]);
  await act(async () => events.changed());
  expect(container.querySelector("[role=dialog]")).not.toBeNull();
  await click("cancel");
});

it("keeps the archive marker and local files when the remote source supplied no path", async () => {
  vi.mocked(ipc.listArchivedSessions).mockResolvedValue([{ ...remote, remotePath: undefined }]);
  await render();
  await click("common.delete");
  await click("confirm");
  expect(ipc.deleteSession).not.toHaveBeenCalled();
  expect(ipc.deleteRemoteSession).not.toHaveBeenCalled();
  expect(ipc.restoreSession).not.toHaveBeenCalled();
  expect(container.querySelector("[role=alert]")?.textContent).toContain("chat.remoteSessionDeletePathMissing");
  expect(container.textContent).toContain(remote.title);
});

it.each(["restored", "rerouted", "unrelated", "failed"])(
  "checks the latest pending archive read before deleting (%s)",
  async outcome => {
    await render();
    await click("common.delete");
    const read = Promise.withResolvers<SessionMeta[]>();
    vi.mocked(ipc.listArchivedSessions).mockReturnValueOnce(read.promise);
    await act(async () => events.changed());
    await click("confirm");
    expect(ipc.deleteSession).not.toHaveBeenCalled();
    await act(async () => {
      if (outcome === "failed") read.reject(new Error("offline"));
      else if (outcome === "unrelated") read.resolve([local]);
      else if (outcome === "rerouted") read.resolve([{ ...local, filePath: "/moved" }]);
      else read.resolve([]);
    });
    expect(ipc.deleteSession).toHaveBeenCalledTimes(outcome === "unrelated" ? 1 : 0);
    expect(ipc.deleteRemoteSession).not.toHaveBeenCalled();
    expect(ipc.restoreSession).not.toHaveBeenCalled();
    if (outcome === "failed") expect(container.querySelector("[role=alert]")?.textContent).toContain("offline");
  },
);

it("rechecks after a failed pending archive read before accepting the user's retry", async () => {
  await render();
  vi.mocked(ipc.listArchivedSessions).mockRejectedValueOnce(new Error("offline"));
  await act(async () => events.changed());
  expect(container.querySelector("[role=alert]")?.textContent).toContain("offline");
  await click("common.delete");
  const retry = Promise.withResolvers<SessionMeta[]>();
  vi.mocked(ipc.listArchivedSessions).mockReturnValueOnce(retry.promise);
  await click("confirm");
  expect(ipc.deleteSession).not.toHaveBeenCalled();
  expect(ipc.listArchivedSessions).toHaveBeenCalledTimes(3);
  await act(async () => retry.resolve([local]));
  expect(ipc.deleteSession).toHaveBeenCalledWith(local.engine, local.sessionId);
});

it.each(["local", "remote", "failed"])("retains archived permissions until deletion succeeds (%s)", async mode => {
  const session = mode === "remote" ? remote : local;
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([session]);
  if (mode === "failed") vi.mocked(ipc.deleteSession).mockRejectedValueOnce(new Error("offline"));
  const { engine, sessionId, workspacePath } = session;
  const tab = { engine, sessionId, workspacePath };
  rememberCodexPermission({ ...tab, permission: "bypass" });
  try {
    await render();
    await click("common.delete");
    await click("confirm");
    expect(mode === "remote" ? ipc.deleteRemoteSession : ipc.deleteSession).toHaveBeenCalledTimes(1);
    expect(restoreCodexPermission(tab).permission).toBe(mode === "failed" ? "bypass" : undefined);
  } finally {
    forgetCodexPermissions({ sessionId: session.sessionId });
  }
});

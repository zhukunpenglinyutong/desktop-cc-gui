import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { rememberCodexPermission, restoreCodexPermission } from "@/features/chat/store/permissions";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { ArchivedSessionsSection } from "./ArchivedSessionsSection";

vi.mock("@/components/dialogs", () => ({
  ConfirmDialog: ({ onConfirm }: { onConfirm: () => void }) =>
    <button data-confirm onClick={onConfirm}>Confirm</button>,
}));
vi.mock("@/lib/events", () => ({ listenSessionsChanged: async () => () => {} }));
vi.mock("@/features/chat/store", () => ({
  useChatStore: (select: (state: { workspaces: never[] }) => unknown) => select({ workspaces: [] }),
}));
vi.mock("@/lib/ipc", () => ({
  ipc: { listArchivedSessions: vi.fn(), deleteSession: vi.fn(), deleteRemoteSession: vi.fn(), restoreSession: vi.fn() },
}));

it.each(["local", "remote", "failed"])("clears archived permissions only after a successful delete (%s)", async source => {
  const tab = { engine: "codex", workspacePath: "/demo", sessionId: "archived" };
  const remote = source === "remote";
  const session = { ...tab, title: "Demo", updatedAt: 1, remote, remotePath: remote ? "/remote/file" : undefined };
  vi.clearAllMocks();
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([session as Awaited<ReturnType<typeof ipc.listArchivedSessions>>[number]]).mockResolvedValue([]);
  if (source === "failed") vi.mocked(ipc.deleteSession).mockRejectedValueOnce(new Error("offline"));
  rememberCodexPermission({ ...tab, permission: "bypass" });
  const container = document.createElement("div");
  document.body.append(container);
  const root = createRoot(container);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  try {
    await act(async () => root.render(<ArchivedSessionsSection />));
    const button = Array.from(container.querySelectorAll("button")).find(item => item.textContent.includes(i18n.t("common.delete")));
    expect(button).toBeDefined();
    await act(async () => button!.click());
    await act(async () => container.querySelector<HTMLButtonElement>("[data-confirm]")!.click());
    expect(remote ? ipc.deleteRemoteSession : ipc.deleteSession).toHaveBeenCalledTimes(1);
    expect(restoreCodexPermission(tab).permission).toBe(source === "failed" ? "bypass" : undefined);
  } finally {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
    localStorage.clear();
  }
});

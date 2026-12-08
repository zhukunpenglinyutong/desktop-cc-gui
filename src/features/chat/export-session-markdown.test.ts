import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { save } from "@tauri-apps/plugin-dialog";
import i18n from "@/lib/i18n";
import { ipc, type SessionPage } from "@/lib/ipc";
import { exportSessionMarkdown } from "./export-session-markdown";
import { useChatStore } from "./store";

vi.mock("@tauri-apps/plugin-dialog", () => ({ save: vi.fn(), open: vi.fn() }));
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  isWeb: false,
}));

const session = {
  engine: "claude",
  sessionId: "right-clicked",
  workspacePath: "C:/ws",
  customTitle: "Draft: plans?",
};

const latest: SessionPage = {
  messages: [{ seq: 10, role: "assistant", ts: null, text: "Recent answer" }],
  nextBefore: 10,
  subagentHistory: [],
};

const earliest: SessionPage = {
  messages: [{ seq: 1, role: "user", ts: null, text: "Earlier question" }],
  nextBefore: null,
  subagentHistory: [],
};

describe("exportSessionMarkdown", () => {
  const chosen = "D:\\outside workspace\\选择.md";
  beforeEach(async () => {
    await i18n.changeLanguage("en");
    useChatStore.setState({ actionError: null });
    vi.mocked(save).mockReset().mockResolvedValue(chosen);
    vi.spyOn(ipc, "loadSessionPage").mockResolvedValue(earliest);
    vi.spyOn(ipc, "exportMarkdownFile").mockResolvedValue(undefined);
  });

  afterEach(() => vi.restoreAllMocks());

  it("opens the Markdown save dialog and exports all pages to the selected location", async () => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(latest);

    await exportSessionMarkdown(session);

    expect(save).toHaveBeenCalledExactlyOnceWith({
      title: "Export as Markdown",
      defaultPath: "Draft plans.md",
      filters: [{ name: "Markdown", extensions: ["md"] }],
    });
    expect(ipc.loadSessionPage).toHaveBeenNthCalledWith(1, "claude", "right-clicked", 100);
    expect(ipc.loadSessionPage).toHaveBeenNthCalledWith(2, "claude", "right-clicked", 100, 10);
    expect(ipc.exportMarkdownFile).toHaveBeenCalledExactlyOnceWith(chosen, expect.stringMatching(
      /# Draft: plans\?[\s\S]*## User\n\nEarlier question\n\n## Assistant\n\nRecent answer/,
    ));
    expect(useChatStore.getState().actionError).toBeNull();
  });

  it("cancelling the dialog is silent and performs no history or export IO", async () => {
    vi.mocked(save).mockResolvedValueOnce(null);
    await exportSessionMarkdown(session);

    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBeNull();
  });

  it("uses the remote history reader for remote metadata", async () => {
    const load = vi.spyOn(ipc, "loadRemoteSessionPage").mockResolvedValue(earliest);
    await exportSessionMarkdown({ ...session, remote: true, remotePath: "/home/u/projects/session.jsonl" });
    expect(load).toHaveBeenCalledExactlyOnceWith(
      session.workspacePath, session.engine, session.sessionId, "/home/u/projects/session.jsonl", 100, undefined,
    );
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
  });

  it("surfaces a write failure", async () => {
    vi.mocked(ipc.exportMarkdownFile).mockRejectedValueOnce(new Error("Disk is full"));
    await exportSessionMarkdown(session);
    expect(useChatStore.getState().actionError).toBe("Could not export Markdown. Disk is full");
  });

  it("surfaces a page read failure without writing a partial transcript", async () => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(latest).mockRejectedValueOnce(new Error("Read failed"));
    await exportSessionMarkdown(session);
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBe("Could not export Markdown. Read failed");
  });

  it("fails when the history cursor stops making progress", async () => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValue(latest);
    await exportSessionMarkdown(session);
    expect(ipc.loadSessionPage).toHaveBeenCalledTimes(2);
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toContain("complete conversation history");
  });
});

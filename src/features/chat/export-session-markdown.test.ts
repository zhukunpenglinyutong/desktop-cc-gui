import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc, type SessionPage } from "@/lib/ipc";
import { exportSessionMarkdown } from "./export-session-markdown";
import { useChatStore } from "./store";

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
  const token = "one-time-save-token";
  beforeEach(async () => {
    await i18n.changeLanguage("en");
    useChatStore.setState({ actionError: null });
    vi.spyOn(ipc, "beginMarkdownExport").mockResolvedValue(token);
    vi.spyOn(ipc, "loadSessionPage");
    vi.spyOn(ipc, "loadMarkdownPage").mockResolvedValue(earliest);
    vi.spyOn(ipc, "exportMarkdownFile").mockResolvedValue(undefined);
    vi.spyOn(ipc, "discardMarkdownExport").mockResolvedValue(undefined);
  });

  afterEach(() => vi.restoreAllMocks());

  it("opens the Markdown save dialog and exports all pages to the selected location", async () => {
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValueOnce(latest);

    await exportSessionMarkdown(session);

    expect(ipc.beginMarkdownExport).toHaveBeenCalledExactlyOnceWith("Export as Markdown", "Draft plans.md", { workspacePath: session.workspacePath, engine: session.engine, sessionId: session.sessionId });
    expect(ipc.loadMarkdownPage).toHaveBeenNthCalledWith(1, token, undefined);
    expect(ipc.loadMarkdownPage).toHaveBeenNthCalledWith(2, token, 10);
    expect(ipc.exportMarkdownFile).toHaveBeenCalledExactlyOnceWith(token, expect.stringMatching(
      /# Draft: plans\?[\s\S]*## User\n\nEarlier question\n\n## Assistant\n\nRecent answer/,
    ));
    expect(useChatStore.getState().actionError).toBeNull();
  });

  it("cancelling the dialog is silent and performs no history or export IO", async () => {
    vi.mocked(ipc.beginMarkdownExport).mockResolvedValueOnce(null);
    await exportSessionMarkdown(session);

    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBeNull();
  });

  it("exports remote pages in order from a single export token", async () => {
    const liveReader = vi.spyOn(ipc, "loadRemoteSessionPage");
    const load = vi.mocked(ipc.loadMarkdownPage).mockResolvedValueOnce(latest).mockResolvedValueOnce(earliest);
    const remotePath = "/home/u/projects/session.jsonl";
    await exportSessionMarkdown({ ...session, remote: true, remotePath });
    expect(ipc.beginMarkdownExport).toHaveBeenCalledExactlyOnceWith("Export as Markdown", "Draft plans.md", {
      workspacePath: session.workspacePath,
      engine: session.engine,
      sessionId: session.sessionId,
      remotePath,
    });
    expect(load.mock.calls).toEqual([[token, undefined], [token, 10]]);
    expect(liveReader).not.toHaveBeenCalled();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(ipc.exportMarkdownFile).toHaveBeenCalledExactlyOnceWith(token, expect.stringMatching(
      /Earlier question[\s\S]*Recent answer/,
    ));
  });

  it("does not silently export a local namesake when the remote path is missing", async () => {
    await exportSessionMarkdown({ ...session, remote: true });
    expect(ipc.beginMarkdownExport).not.toHaveBeenCalled();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toContain("complete conversation history");
  });

  it("surfaces a write failure", async () => {
    vi.mocked(ipc.exportMarkdownFile).mockRejectedValueOnce(new Error("Disk is full"));
    await exportSessionMarkdown(session);
    expect(useChatStore.getState().actionError).toBe("Could not export Markdown. Disk is full");
  });

  it("surfaces a page read failure without writing a partial transcript", async () => {
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValueOnce(latest).mockRejectedValueOnce(new Error("Read failed"));
    await exportSessionMarkdown(session);
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toBe("Could not export Markdown. Read failed");
  });

  it.each([
    ["pi", "incomplete pi transcript remote line 2: text block requires a string text payload"],
    ["omp", "incomplete omp transcript remote line 2: text block requires a string text payload"],
    ["claude", "incomplete Claude transcript remote line 2: text block requires a string text payload"],
    ["codex", "incomplete Codex transcript session.jsonl: source changed during read; retry export"],
    ["agy", "incomplete agy transcript session.db step 2: malformed protobuf payload"],
    ["opencode", "Incomplete OpenCode read session.db: missing or invalid message parts"],
  ])("discards the token without writing when a %s snapshot is incomplete", async (engine, reason) => {
    vi.mocked(ipc.loadMarkdownPage).mockRejectedValueOnce(new Error(reason));
    await exportSessionMarkdown({ ...session, engine });
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toContain(reason);
  });

  it("fails when the history cursor stops making progress", async () => {
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValue(latest);
    await exportSessionMarkdown(session);
    expect(ipc.loadMarkdownPage).toHaveBeenCalledTimes(2);
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toContain("complete conversation history");
  });
});

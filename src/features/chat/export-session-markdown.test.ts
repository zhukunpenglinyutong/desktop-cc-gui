import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc, type SessionPage } from "@/lib/ipc";
import { exportSessionMarkdown } from "./export-session-markdown";
import { useChatStore } from "./store";
import { buildBotBlock } from "./components/agent-block";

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
  const oldBytes = new TextEncoder().encode("existing Markdown");
  let destination: Uint8Array;
  let writes: number;

  beforeEach(async () => {
    await i18n.changeLanguage("en");
    useChatStore.setState({ actionError: null });
    vi.spyOn(ipc, "beginMarkdownExport").mockResolvedValue(token);
    vi.spyOn(ipc, "loadSessionPage");
    vi.spyOn(ipc, "loadMarkdownPage").mockResolvedValue(earliest);
    destination = oldBytes.slice();
    writes = 0;
    vi.spyOn(ipc, "exportMarkdownFile").mockImplementation(async (_, content) => {
      destination = new TextEncoder().encode(content);
      writes++;
    });
    vi.spyOn(ipc, "discardMarkdownExport").mockResolvedValue(undefined);
  });

  afterEach(() => vi.restoreAllMocks());

  function expectUnchangedDestination() {
    expect(writes).toBe(0);
    expect(destination).toEqual(oldBytes);
  }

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

  it("binds a local selection to its indexed file while the native dialog is open", async () => {
    const filePath = "C:/sessions/selected.jsonl";
    await exportSessionMarkdown({ ...session, filePath });
    expect(ipc.beginMarkdownExport).toHaveBeenCalledWith(expect.any(String), expect.any(String),
      { engine: session.engine, sessionId: session.sessionId, workspacePath: session.workspacePath, expectedFilePath: filePath });
  });

  it("cancelling the dialog is silent and performs no history or export IO", async () => {
    vi.mocked(ipc.beginMarkdownExport).mockResolvedValueOnce(null);
    await exportSessionMarkdown(session);

    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(ipc.loadMarkdownPage).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).not.toHaveBeenCalled();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expectUnchangedDestination();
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
    expectUnchangedDestination();
    expect(ipc.beginMarkdownExport).not.toHaveBeenCalled();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toContain("complete conversation history");
  });

  it("surfaces a write failure", async () => {
    vi.mocked(ipc.exportMarkdownFile).mockRejectedValueOnce(new Error("Disk is full"));
    await exportSessionMarkdown(session);
    expectUnchangedDestination();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toBe("Could not export Markdown. Disk is full");
  });

  it("surfaces a page read failure without writing a partial transcript", async () => {
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValueOnce(latest).mockRejectedValueOnce(new Error("Read failed"));
    await exportSessionMarkdown(session);
    expectUnchangedDestination();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toBe("Could not export Markdown. Read failed");
  });

  it.each(["pi", "omp", "codex"])("rejects a %s snapshot with no visible turns", async (engine) => {
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValueOnce({
      messages: [],
      nextBefore: null,
      subagentHistory: [],
    });

    await exportSessionMarkdown({ ...session, engine });

    expectUnchangedDestination();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toBe(
      "Could not export Markdown. Could not read the complete conversation history.",
    );
  });

  it.each([
    { seq: 1, role: "tool", text: "Read", ts: null },
    { seq: 1, role: "user", text: "  \n\t", ts: null },
    { seq: 1, role: "assistant", text: "", imageCount: 0, images: ["legacy"], ts: null },
    { seq: 1, role: "user", text: buildBotBlock({ name: "Test", body: "hidden" }), hostAppendedBot: true, ts: null },
  ])("rejects a page containing no eligible visible body %#", async (message) => {
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValueOnce({ ...earliest, messages: [message] });

    await exportSessionMarkdown(session);

    expectUnchangedDestination();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toContain("complete conversation history");
  });

  it.each([
    { messages: null },
    { messages: [null] },
    { messages: [{ ...earliest.messages[0], text: 3 }] },
    { messages: [{ ...earliest.messages[0], imageCount: -1 }] },
    { messages: [{ ...earliest.messages[0], imageCount: 1.5 }] },
    { messages: [{ ...earliest.messages[0], images: "invalid" }] },
    { nextBefore: 11 },
    { nextBefore: Number.MAX_SAFE_INTEGER + 1 },
    { nextBefore: undefined },
  ])("rejects malformed later page %# after reading valid turns", async (invalid) => {
    vi.mocked(ipc.loadMarkdownPage)
      .mockResolvedValueOnce(latest)
      .mockResolvedValueOnce({ ...earliest, ...invalid } as SessionPage);
    await exportSessionMarkdown(session);
    expectUnchangedDestination();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toContain("complete conversation history");
  });

  it.each([0, 1])("checks the UTF-8 size of the body and the formatted document (extra bytes %i)", async extra => {
    const text = "😀".repeat(8 * 1024 * 1024) + "x".repeat(extra);
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValueOnce({
      ...earliest, messages: [{ ...earliest.messages[0], role: "assistant", text }],
    });
    await exportSessionMarkdown(session);
    expectUnchangedDestination();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toContain("32 MiB");
  });

  it("counts visible turns across pages before formatting", async () => {
    vi.mocked(ipc.loadMarkdownPage)
      .mockResolvedValueOnce({ messages: [], nextBefore: 10, subagentHistory: [] })
      .mockResolvedValueOnce({
        messages: [{ seq: 1, role: "user", text: "Question", ts: null }],
        nextBefore: null,
        subagentHistory: [],
      });

    await exportSessionMarkdown(session);

    expect(ipc.exportMarkdownFile).toHaveBeenCalledExactlyOnceWith(
      token,
      expect.stringContaining("Question"),
    );
    expect(ipc.discardMarkdownExport).not.toHaveBeenCalled();
  });

  it("exports an image-only page from its count without materializing image data", async () => {
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValueOnce({
      messages: [{ seq: 1, role: "assistant", text: "", imageCount: 2, ts: null }],
      nextBefore: null,
      subagentHistory: [],
    });

    await exportSessionMarkdown(session);

    const [, content] = vi.mocked(ipc.exportMarkdownFile).mock.calls[0] ?? [];
    expect(content).toContain("Image attachments (2)");
    expect(content).not.toMatch(/base64|ccgui-image/);
  });

  it("keeps the old destination untouched when the source identity is rejected", async () => {
    vi.mocked(ipc.beginMarkdownExport).mockRejectedValueOnce(new Error("export_source_mismatch"));

    await exportSessionMarkdown(session);

    expectUnchangedDestination();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toContain(i18n.t("chat.exportMarkdown.sourceError"));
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
    expectUnchangedDestination();
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toContain(reason);
  });

  it("fails when the history cursor stops making progress", async () => {
    vi.mocked(ipc.loadMarkdownPage).mockResolvedValue(latest);
    await exportSessionMarkdown(session);
    expectUnchangedDestination();
    expect(ipc.loadMarkdownPage).toHaveBeenCalledTimes(2);
    expect(ipc.exportMarkdownFile).not.toHaveBeenCalled();
    expect(ipc.discardMarkdownExport).toHaveBeenCalledExactlyOnceWith(token);
    expect(useChatStore.getState().actionError).toContain("complete conversation history");
  });
});

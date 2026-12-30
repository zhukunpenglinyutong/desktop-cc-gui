import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../transport";
import { conversationCommands as commands } from "./conversation-commands";

vi.mock("../transport", () => ({ invoke: vi.fn(), isWeb: false }));

describe("rewind and explicit channel IPC", () => {
  const source = { engine: "codex", sessionId: "source" };
  const channel = { providerId: "chosen-channel", modelProvider: "chosen-model-provider" };
  const anchor = {
    userTextSha256: "previous", seqHint: 1, tailOccurrence: 0,
    rewindBefore: { userTextSha256: "selected", transcriptTimestamp: "2026-12-19T00:00:00Z", transcriptSeq: 3 },
  };

  beforeEach(() => vi.mocked(invoke).mockReset());

  it("omits both optional fields for a tip fork", async () => {
    await commands.forkSession("codex", "source");
    expect(vi.mocked(invoke).mock.calls).toStrictEqual([["fork_session", { ...source, at: null }]]);
  });

  it.each([false, true])("preserves an explicit forRevert=%s without a channel", async (forRevert) => {
    await commands.forkSession("codex", "source", null, forRevert);
    expect(vi.mocked(invoke).mock.calls).toStrictEqual([["fork_session", { ...source, at: null, forRevert }]]);
  });

  it("passes an explicit channel alone and propagates native channel rejection without retry", async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error("invalid channel"));
    await expect(commands.forkSession("codex", "source", undefined, channel)).rejects.toThrow("invalid channel");
    expect(vi.mocked(invoke).mock.calls).toStrictEqual([["fork_session", { ...source, at: null, codexChannel: channel }]]);
  });

  it("forwards the verified cut and revision, and only the paths approved for restore", async () => {
    vi.mocked(invoke).mockResolvedValueOnce("preview-revision");
    const sourceRevision = await commands.previewRewindFork("codex", "source", anchor);
    await commands.forkSession("codex", "source", { ...anchor, sourceRevision }, true);
    const turn = { userTextSha256: "selected", liveTurnId: "turn" };
    await commands.previewTurnFiles("codex", "source", "/repo", turn);
    await commands.restoreTurnFiles("codex", "source", "/repo", turn, ["note.txt"]);
    const files = { ...source, workspacePath: "/repo", anchor: turn };
    expect(vi.mocked(invoke).mock.calls).toStrictEqual([
      ["preview_rewind_fork", { ...source, at: anchor }],
      ["fork_session", { ...source, at: { ...anchor, sourceRevision: "preview-revision" }, forRevert: true }],
      ["preview_turn_files", files],
      ["restore_turn_files", { ...files, approvedPaths: ["note.txt"] }],
    ]);
  });
});

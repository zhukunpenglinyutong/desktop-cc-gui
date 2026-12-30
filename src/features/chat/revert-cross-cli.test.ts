import { resetStore, WS } from "./chat-store-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type Message } from "@/lib/ipc";
import { sha256Hex } from "@/lib/sha256";
import { indexTurnAnchors } from "./components/turn-anchors";
import { engineSupportsFork, revertUnavailableReason } from "./fork";
import { sessionKey, useChatStore } from "./store";
import { REWIND_ATTACHMENTS_ID, REWIND_CONTEXT_ID } from "./store/rewind-context";
import { EMPTY_SESSION } from "./store/stream";
import type { PendingRevert } from "./store/types";

const uuid = "4dde0974-0c0a-47c8-a656-83d089236aa0";
const branch = "4dde0974-0c0a-47c8-a656-83d089236aa1";
const cases = [
  { engine: "claude", id: uuid, resume: branch },
  { engine: "codex", id: uuid, resume: branch },
  { engine: "opencode", id: "ses_original", resume: null },
  { engine: "pi", id: uuid, resume: null },
  { engine: "omp", id: uuid, resume: null },
  { engine: "kimi", id: "kimi-original", resume: null },
  { engine: "minimax", id: "mvs_original", resume: null },
  { engine: "qoder", id: uuid, resume: null },
  { engine: "grok", id: "grok-original", resume: null },
  { engine: "codebuddy", id: uuid, resume: null },
  { engine: "dsh", id: `session-${uuid}`, resume: `session-${branch}` },
  { engine: "agy", id: uuid, resume: null },
];
const state = useChatStore.getState;
const rows: Message[] = [
  { seq: 1, role: "user", text: "继续 😀", ts: "1000" },
  { seq: 2, role: "tool", text: "Edit", path: "a.txt", ts: "1001" },
  { seq: 3, role: "tool", text: "Edit", path: "b.txt", ts: "1002" },
  { seq: 4, role: "assistant", text: "kept reply", ts: "1003" },
  { seq: 5, role: "user", text: "继续 😀", ts: "2000" },
  { seq: 6, role: "assistant", text: "discarded reply", ts: "2001" },
  { seq: 7, role: "user", text: "discarded question", ts: "3000" },
];

function open(engine: string, id: string, selected = rows[4]): PendingRevert {
  const tab = { engine, sessionId: id, workspacePath: WS };
  const key = sessionKey(engine, id, WS);
  useChatStore.setState({
    openTabs: [tab], active: tab, activeEngine: engine, sessions: [], actionError: null,
    bySession: { [key]: { ...EMPTY_SESSION, messages: rows } },
  });
  const anchors = indexTurnAnchors(rows);
  const previous = anchors.previous.get(selected);
  return {
    ...tab, mode: "edit", text: selected.text, images: ["draft.png"],
    turnAnchor: {
      userTextSha256: sha256Hex(selected.text), seqHint: selected.seq,
      transcriptTimestamp: selected.ts!, tailOccurrence: anchors.fork.get(selected)!.tail,
    },
    forkAnchor: previous && engineSupportsFork(engine) ? {
      userTextSha256: sha256Hex(previous.text), seqHint: previous.seq, tailOccurrence: previous.tail,
    } : null,
  };
}

beforeEach(() => {
  resetStore();
  vi.clearAllMocks();
  vi.mocked(ipc.previewRewindFork).mockResolvedValue("revision");
  vi.mocked(ipc.loadSessionPage).mockResolvedValue({ messages: rows.slice(0, 4), nextBefore: null, subagentHistory: [] });
  vi.mocked(ipc.previewTurnFiles).mockResolvedValue({
    available: false, incomplete: false, files: [], conflicts: [], otherRunning: false,
  });
  vi.mocked(ipc.sendMessage).mockImplementation(async request => ({
    runId: request.runId!, sessionId: request.sessionId ?? "created",
  }));
});

describe.each(cases)("$engine edit and rewind", ({ engine, id, resume }) => {
  it("sends only the retained prefix to the correct session and restores only approved paths", async () => {
    const request = open(engine, id);
    const files = engine !== "dsh" && engine !== "agy";
    if (files) {
      vi.mocked(ipc.previewTurnFiles).mockResolvedValueOnce({
        available: true, incomplete: false, files: ["a.txt", "b.txt"], conflicts: ["later.txt"], otherRunning: false,
      });
      vi.mocked(ipc.restoreTurnFiles).mockResolvedValueOnce({ reverted: ["a.txt"], conflicts: ["b.txt"] });
    }
    if (resume) vi.mocked(ipc.forkSession).mockResolvedValueOnce({
      sourceEngine: engine, sourceSessionId: id, sourceTitle: "source", targetSessionId: resume,
      workspacePath: WS, atTip: false, keepRecords: 4,
    });
    await state().requestRevert(request);
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    const key = sessionKey(engine, resume, WS);
    expect(await state().confirmPendingRevert()).toBe(key);
    expect(state().active).toMatchObject({ engine, sessionId: resume, workspacePath: WS });
    expect(state().drafts[key]).toBe(request.text);
    expect(state().composerAttachments[key].images).toEqual(request.images);
    if (files) {
      expect(ipc.restoreTurnFiles).toHaveBeenCalledWith(engine, id, WS, request.turnAnchor, ["a.txt", "b.txt"]);
    } else {
      expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    }
    if (resume) {
      const anchor = { ...request.forkAnchor, rewindBefore: {
        userTextSha256: request.turnAnchor.userTextSha256, transcriptSeq: 5, transcriptTimestamp: "2000", tailOccurrence: 0,
      } };
      expect(ipc.previewRewindFork).toHaveBeenCalledWith(engine, id, anchor);
      expect(ipc.forkSession).toHaveBeenCalledWith(engine, id, { ...anchor, sourceRevision: "revision" }, true);
    } else {
      expect(ipc.previewRewindFork).not.toHaveBeenCalled();
      expect(ipc.forkSession).not.toHaveBeenCalled();
      expect(state().bySession[key].messages.map(m => m.role)).toEqual(["user", "tool", "tool", "assistant", "revert_notice"]);
    }
    expect(await state().send("edited", request.images)).toBe(true);
    const [sent] = vi.mocked(ipc.sendMessage).mock.calls[0];
    expect(sent).toMatchObject({ engine, sessionId: resume, prompt: "edited", imagePaths: request.images });
    expect(sent.promptContributions?.map(part => part.id)).toEqual(resume
      ? ["host:internal-instructions-reset:", REWIND_ATTACHMENTS_ID]
      : [REWIND_CONTEXT_ID]);
    if (!resume) {
      const summary = sent.promptContributions![0].content;
      expect(summary).toMatch(/继续 😀.*a\.txt.*b\.txt.*kept reply/s);
      expect(summary.match(/继续 😀/g)).toHaveLength(1);
      expect(summary).not.toContain("discarded");
    }
  });

  it("cancels without side effects, then reverts the first turn to a clean pending chat", async () => {
    const request = { ...open(engine, id, rows[0]), mode: "revert" as const };
    await state().requestRevert(request);
    state().dismissPendingRevert();
    await state().confirmPendingRevert();
    expect(state().active?.sessionId).toBe(id);
    await state().requestRevert(request);
    await state().confirmPendingRevert();
    const key = sessionKey(engine, null, WS);
    expect(state().active).toMatchObject({ engine, sessionId: null });
    expect(state().drafts[key]).toBeUndefined();
    expect(state().bySession[key].messages).toEqual([]);
    expect(state().bySession[key].continuation).toBeUndefined();
    expect(ipc.previewRewindFork).not.toHaveBeenCalled();
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it("keeps the summary after rejected input and never retries a read-only historical question", async () => {
    const request = open(engine, id);
    vi.mocked(ipc.previewRewindFork).mockRejectedValue("rewind_native_context_too_large");
    await state().requestRevert(request);
    const key = sessionKey(engine, null, WS);
    expect(await state().confirmPendingRevert()).toBe(key);
    const summary = state().bySession[key].continuation;
    expect(summary).toContain("kept reply");
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce("session image is unavailable");
    expect(await state().send("correct me", request.images)).toBe(false);
    expect(state().bySession[key].continuation).toBe(summary);
    expect(await state().resendLastUser(key)).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(await state().send("corrected", [])).toBe(true);
    const [sent] = vi.mocked(ipc.sendMessage).mock.calls[1];
    expect(sent).toMatchObject({ engine, sessionId: null, prompt: "corrected" });
    expect(sent.promptContributions).toEqual([expect.objectContaining({ id: REWIND_CONTEXT_ID, content: summary })]);
    expect(state().bySession[sessionKey(engine, "created", WS)].continuation).toBeUndefined();
  });

  it("rejects live, unsaved, remote and busy sessions", async () => {
    const request = open(engine, id);
    const ready = { sessionId: id, live: false, remote: false, pending: false };
    expect(revertUnavailableReason({ ...ready, remote: true })).toBe("remote");
    expect(revertUnavailableReason({ ...ready, sessionId: null })).toBe("unsaved");
    expect(revertUnavailableReason({ ...ready, live: true })).toBe("live");
    expect(revertUnavailableReason({ ...ready, pending: true })).toBe("busy");
    const key = sessionKey(engine, id, WS);
    useChatStore.setState({ streamingByKey: { [key]: true } });
    expect(await state().revertTurn(engine, id, WS, request.turnAnchor, request.forkAnchor)).toBeNull();
    expect(ipc.previewTurnFiles).not.toHaveBeenCalled();
    expect(ipc.forkSession).not.toHaveBeenCalled();
  });
});

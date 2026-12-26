import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type ForkPlan, type Message, type SessionPage } from "@/lib/ipc";
import { sha256Hex } from "@/lib/sha256";
import { useChatStore } from "./store";
import { ownershipCountsForTests } from "./store/ownership";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";
import type { PendingRevert } from "./store/types";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    previewRewindFork: vi.fn(),
    forkSession: vi.fn(),
    previewTurnFiles: vi.fn(),
    restoreTurnFiles: vi.fn(),
    loadSessionPage: vi.fn(),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    resolveEnabledBuiltInAgent: vi.fn(async () => null),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const source = { engine: "codex", sessionId: "source", workspacePath: "/rewind" };
const other = { ...source, sessionId: "other" };
const sourceKey = sessionKey(source.engine, source.sessionId, source.workspacePath);
const plan: ForkPlan = {
  sourceEngine: source.engine, sourceSessionId: source.sessionId, sourceTitle: "original",
  targetSessionId: "branch", atTip: false, keepRecords: 2,
};
const branchKey = sessionKey(source.engine, plan.targetSessionId, source.workspacePath);
const changed = "rewind_source_changed: selected message is ambiguous; refresh history";
const ambiguous = "rewind_source_changed: selected turn is ambiguous; refresh the conversation and try again";
const previous: Message = { seq: 1, role: "user", text: "keep UTC", ts: null };
const target: Message = { seq: 2, role: "user", text: "continue", ts: "2026-12-19T01:00:00Z" };
const edit: PendingRevert = {
  ...source, mode: "edit", text: target.text, images: ["original.png"],
  turnAnchor: { userTextSha256: sha256Hex(target.text), seqHint: target.seq, tailOccurrence: 0 },
  forkAnchor: { userTextSha256: sha256Hex(previous.text), seqHint: previous.seq, tailOccurrence: 0 },
};
const store = useChatStore.getState;
const page = (messages: Message[], nextBefore: number | null = null): SessionPage =>
  ({ messages, nextBefore, subagentHistory: [] });

function open(messages: Message[], nextBefore: number | null = null) {
  useChatStore.setState({
    openTabs: [source, other], active: source, activeEngine: source.engine, sessions: [],
    bySession: {
      [sourceKey]: { ...EMPTY_SESSION, messages, nextBefore },
      [sessionKey(other.engine, other.sessionId, other.workspacePath)]: { ...EMPTY_SESSION, messages: [previous] },
    },
    streamingByKey: {}, forkingByKey: {}, actionError: null,
    drafts: {}, composerAttachments: {}, parkedPendingChats: {},
    pendingRevert: null, revertPreview: null,
  });
}

beforeEach(() => {
  localStorage.clear();
  vi.clearAllMocks();
  vi.mocked(ipc.previewRewindFork).mockResolvedValue("revision");
  vi.mocked(ipc.forkSession).mockResolvedValue(plan);
  vi.mocked(ipc.previewTurnFiles).mockResolvedValue({
    available: true, files: ["test.txt"], conflicts: [], incomplete: false, otherRunning: false,
  });
  vi.mocked(ipc.restoreTurnFiles).mockResolvedValue({ reverted: ["test.txt"], conflicts: [] });
  vi.mocked(ipc.loadSessionPage).mockReset().mockResolvedValue(page([]));
  open([previous, target]);
});

describe("rewind identity", () => {
  const second = { ...target, seq: 3, ts: "2026-12-19T02:00:00Z" };
  const third = { ...target, seq: 4, ts: "2026-12-19T03:00:00Z" };
  const live = { ...target, liveTurnId: "selected" };

  it.each([
    { tailOccurrence: 1, seqHint: target.seq },
    { seqHint: target.seq },
  ])("never promotes a positional hint after a third identical prompt is appended (%j)", async (hints) => {
    open([previous, live, { ...second, liveTurnId: "later" }]);
    vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce(changed);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(page([previous, target, second, third]));
    await store().requestRevert({
      ...edit, turnAnchor: { userTextSha256: sha256Hex(target.text), liveTurnId: live.liveTurnId, ...hints },
    });
    expect(ipc.previewRewindFork).toHaveBeenCalledTimes(1);
    expect(store().revertPreview).toEqual({ error: ambiguous });
    await store().confirmPendingRevert();
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
  });

  it("refuses a shifted summary boundary after a duplicate with the same timestamp", async () => {
    open([previous, target, { ...target, seq: 3 }]);
    vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce("rewind_native_unavailable");
    await store().requestRevert({
      ...edit, turnAnchor: { ...edit.turnAnchor, transcriptTimestamp: target.ts! },
    });
    expect(store().revertPreview).toEqual({ error: ambiguous });
    await store().confirmPendingRevert();
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
  });

  it("rejects a live ID duplicated on an older page", async () => {
    open([previous, live]);
    vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce(changed);
    vi.mocked(ipc.loadSessionPage)
      .mockResolvedValueOnce(page([{ ...second, liveTurnId: live.liveTurnId }], second.seq))
      .mockResolvedValueOnce(page([previous, live]));
    await store().requestRevert({ ...edit, turnAnchor: { ...edit.turnAnchor, liveTurnId: live.liveTurnId } });
    expect(store().revertPreview).toEqual({ error: ambiguous });
    expect(ipc.previewRewindFork).toHaveBeenCalledTimes(1);
  });

  it("does not treat a timestamp as unique just because its duplicate is on another page", async () => {
    const appended = { ...target, seq: 5 };
    open([appended], appended.seq);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(page([previous, target]));
    await store().requestRevert({
      ...edit, forkAnchor: null,
      turnAnchor: { ...edit.turnAnchor, transcriptTimestamp: target.ts! },
    });
    expect(store().revertPreview).toEqual({ error: ambiguous });
    expect(ipc.previewRewindFork).not.toHaveBeenCalled();
  });

  it("stops fetching older pages after the preview is dismissed", async () => {
    open([target], 10);
    const pageInFlight = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pageInFlight.promise).mockResolvedValueOnce(page([previous]));
    const preparing = store().requestRevert({ ...edit, forkAnchor: null });
    await vi.waitFor(() => expect(ipc.loadSessionPage).toHaveBeenCalledOnce());
    store().dismissPendingRevert();
    pageInFlight.resolve(page([{ seq: 9, role: "tool", text: "read", ts: null }], 9));
    await preparing;
    expect(ipc.loadSessionPage).toHaveBeenCalledOnce();
    expect(ipc.previewRewindFork).not.toHaveBeenCalled();
    expect(store().revertPreview).toBeNull();
  });

  it("refuses to project a unique local ID onto a colliding transcript timestamp", async () => {
    open([previous, live]);
    vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce(changed);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(page([previous, live, { ...second, ts: live.ts }]));
    await store().requestRevert({ ...edit, turnAnchor: { ...edit.turnAnchor, liveTurnId: live.liveTurnId } });
    expect(store().revertPreview).toEqual({ error: ambiguous });
    expect(ipc.previewRewindFork).toHaveBeenCalledTimes(1);
  });

  it("does not retry a changed revision or turn it into a summary", async () => {
    const revisionError = "rewind_source_changed: preview again";
    vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce(revisionError);
    await store().requestRevert({ ...edit, turnAnchor: { ...edit.turnAnchor, liveTurnId: live.liveTurnId } });
    expect(store().revertPreview).toEqual({ error: revisionError });
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(ipc.previewRewindFork).toHaveBeenCalledTimes(1);
  });
});

describe("rewind history pagination", () => {
  const selected = { ...target, seq: 2002 };
  const request = { ...edit, turnAnchor: { ...edit.turnAnchor, seqHint: selected.seq }, forkAnchor: null };

  it("finds a predecessor on page five through 2,000 tools and displays only 500 history rows", async () => {
    open([selected], selected.seq);
    const tools = Array.from({ length: 2000 }, (_, i) => ({ role: "tool", seq: i + 2, text: "Read", ts: null }));
    const history = [previous, ...tools];
    vi.mocked(ipc.loadSessionPage).mockImplementation(async (_, _id, limit, before) => {
      const end = before! - 1;
      const start = Math.max(0, end - limit!);
      return page(history.slice(start, end), start ? history[start].seq : null);
    });
    vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce("rewind_native_unavailable");
    await store().requestRevert(request);
    expect(vi.mocked(ipc.loadSessionPage).mock.calls.map((call) => call[3])).toEqual([2002, 1502, 1002, 502, 2]);
    expect(ipc.previewRewindFork).toHaveBeenCalledWith(source.engine, source.sessionId, {
      ...edit.forkAnchor, rewindBefore: { userTextSha256: edit.turnAnchor.userTextSha256, tailOccurrence: 0 },
    });
    const preview = store().revertPreview;
    if (!preview || "error" in preview || preview.context.kind !== "summary") throw new Error("expected summary");
    expect(preview.context.messages).toEqual([previous, ...tools.slice(-499)]);
    expect(preview.context.continuation).toContain(previous.text);
    expect(preview.context.continuation).not.toContain(selected.text);
  });

  it.each([2002, 2003, undefined, NaN])("rejects a stalled or incomplete cursor (%s)", async (cursor) => {
    open([selected], selected.seq);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ ...page([previous]), nextBefore: cursor as number });
    await store().requestRevert(request);
    expect(store().revertPreview).toEqual({ error: "history pagination did not advance" });
    expect(ipc.loadSessionPage).toHaveBeenCalledTimes(1);
    expect(ipc.previewRewindFork).not.toHaveBeenCalled();
  });

  it("only returns fresh once a fifth page confirms the beginning", async () => {
    open([selected], 6);
    const last = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockImplementation(async (_, _id, _limit, before) => {
      if (before === 2) return last.promise;
      const seq = before! - 1;
      return page([{ role: "tool", seq, text: "Read", ts: null }], seq);
    });
    const pending = store().requestRevert(request);
    await vi.waitFor(() => expect(ipc.loadSessionPage).toHaveBeenCalledTimes(5));
    expect(store().revertPreview).toBeNull();
    last.resolve(page([{ role: "tool", seq: 1, text: "Read", ts: null }]));
    await pending;
    expect(store().revertPreview).toMatchObject({ context: { kind: "fresh" } });
  });
});

describe("rewind tab lifetime", () => {
  afterEach(() => {
    expect(ownershipCountsForTests().tabs).toBe(0);
    expect(store().forkingByKey).toEqual({});
  });

  function reopenSource() {
    store().closeTab(source.engine, source.sessionId, source.workspacePath);
    store().focusTab(source.engine, source.sessionId, source.workspacePath);
    store().focusTab(other.engine, other.sessionId, other.workspacePath);
    expect(store().openTabs.some((tab) => tab.sessionId === source.sessionId)).toBe(true);
  }

  async function startFork() {
    const fork = Promise.withResolvers<ForkPlan>();
    vi.mocked(ipc.forkSession).mockReturnValueOnce(fork.promise);
    await store().requestRevert(edit);
    const confirmed = store().confirmPendingRevert();
    expect(ipc.forkSession).toHaveBeenCalledOnce();
    return { fork, confirmed };
  }

  it("does not replace a reopened source, restore files, inject attachments or steal focus", async () => {
    const { fork, confirmed } = await startFork();
    reopenSource();
    const attachments = { images: ["reopened.png"], previews: {}, error: null };
    useChatStore.setState({ drafts: { [sourceKey]: "new draft" }, composerAttachments: { [sourceKey]: attachments } });
    const before = store().openTabs;
    fork.resolve(plan);
    expect(await confirmed).toBeUndefined();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    expect(store().openTabs).toEqual(before);
    expect(store().active).toEqual(other);
    expect(store().drafts).toEqual({ [sourceKey]: "new draft" });
    expect(store().composerAttachments).toEqual({ [sourceKey]: attachments });
    expect(store().bySession[branchKey]).toBeUndefined();
  });

  it("acquires ownership before direct revert preflight and skips a stale fork", async () => {
    const preview = Promise.withResolvers<string>();
    vi.mocked(ipc.previewRewindFork).mockReturnValueOnce(preview.promise);
    const pending = store().revertTurn(source.engine, source.sessionId, source.workspacePath, edit.turnAnchor, edit.forkAnchor);
    expect(ownershipCountsForTests().tabs).toBe(1);
    reopenSource();
    preview.resolve("revision");
    expect(await pending).toBeNull();
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
  });

  it("ignores a late native failure instead of reopening the summary dialog", async () => {
    const { fork, confirmed } = await startFork();
    reopenSource();
    fork.reject("rewind_native_unavailable");
    expect(await confirmed).toBeUndefined();
    expect(store().pendingRevert).toBeNull();
    expect(store().actionError).toBeNull();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
  });

  it("discards a late restore result when the source was reopened during restore", async () => {
    const restore = Promise.withResolvers<Awaited<ReturnType<typeof ipc.restoreTurnFiles>>>();
    vi.mocked(ipc.restoreTurnFiles).mockReturnValueOnce(restore.promise);
    const { fork, confirmed } = await startFork();
    fork.resolve(plan);
    await vi.waitFor(() => expect(ipc.restoreTurnFiles).toHaveBeenCalledOnce());
    reopenSource();
    restore.resolve({ reverted: [], conflicts: ["test.txt"] });
    expect(await confirmed).toBeUndefined();
    expect(store().actionError).toBeNull();
    expect(store().active).toEqual(other);
    expect(store().composerAttachments[branchKey]).toBeUndefined();
  });

  it("keeps the fork valid across an ordinary focus switch and tab metadata update", async () => {
    const { fork, confirmed } = await startFork();
    store().focusTab(other.engine, other.sessionId, other.workspacePath);
    useChatStore.setState((s) => ({ openTabs: s.openTabs.map((tab) => ({ ...tab, model: "new-model" })) }));
    fork.resolve(plan);
    expect(await confirmed).toBe(branchKey);
    expect(ipc.restoreTurnFiles).toHaveBeenCalledOnce();
    expect(store().openTabs.map((tab) => tab.sessionId)).toEqual([plan.targetSessionId, other.sessionId]);
    expect(store().drafts[branchKey]).toBe(edit.text);
    expect(store().composerAttachments[branchKey]?.images).toEqual(edit.images);
  });
});

import { draftIpc } from "../chat-ipc-test-fixture";
import { deps, resetDraft } from "../chat-turn-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import { useChatStore } from "../store";
import { ipc } from "@/lib/ipc";
import { NO_ATTACHMENT_MOVES, resolveAttachmentKey } from "./attachments";
import { handleEngineEvents } from "./engine-events";
import { sessionKey } from "./persistence";
import { EMPTY_SESSION, routeRun } from "./stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    ...draftIpc(),
    resolveEnabledBuiltInAgent: vi.fn(),
    listPlanReviews: vi.fn(async () => []),
    archiveSession: vi.fn(async () => {}),
    listEngines: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listWorkspaces: vi.fn(async () => []),
    removeWorkspace: vi.fn(async () => {}),
  },
}));
const { watchTab, watchDraft } = await import("./ownership");
const { clearSelectedBot, getSelectedBot, parkSelectedBot, selectSelectedBot, watchSelectedBot } = await import("@/features/bots/selected-bot");

const WS = "/tmp/ws";
const PENDING = sessionKey("claude", null, WS);
const NATIVE = sessionKey("claude", "s-1", WS);

let runId: string;
let runCounter = 0;

function sessionEvent(): EngineEventPayload {
  return {
    runId,
    sessionId: "s-1",
    engine: "claude",
    seq: 1,
    kind: "session",
    data: "s-1",
  };
}

function attachments(paths: string[]) {
  return {
    images: paths,
    previews: Object.fromEntries(
      paths.map((p) => [p, { url: "data:image/png;base64,AA==", name: p }]),
    ),
    error: null,
  };
}

describe("composer attachments follow their session key", () => {
  beforeEach(() => {
    runId = `attachments-${++runCounter}`;
    resetDraft("claude", {
      archivedSessionKeys: {},
      sessions: [],
      parkedPendingChats: {},
      pendingRuntimeSwitch: null,
      composerAttachments: {},
      composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    });
  });

  /** Where a picture whose save started at `since` under `key` lands now. */
  function landing(key: string, since: number) {
    return resolveAttachmentKey(
      useChatStore.getState().composerAttachmentMoves,
      key,
      since,
    );
  }

  it("retires pending uploads when editing C without revoking the tab preparing A", async () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    const queue = [
      { id: "A", text: "first", images: ["first.png"], queuedAt: 1 },
      { id: "C", text: "edit me", images: ["edit.png"], queuedAt: 2 },
    ];
    useChatStore.setState({ openTabs: [tab], active: tab, bySession: { [PENDING]: { ...EMPTY_SESSION, queue } } });
    const chat = useChatStore.getState();
    const since = chat.composerAttachmentMoves.seq;
    const owner = watchTab(PENDING);
    const draft = watchDraft(PENDING);
    const preset = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(preset.promise);
    vi.mocked(ipc.sendMessage).mockClear();
    selectSelectedBot(WS, null, { id: "bot", name: "A", avatar: { type: "emoji", value: "A" }, source: "builtIn" }, tab.engine);
    try {
      const sending = chat.sendQueuedNow("A", PENDING);
      expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce();
      expect(chat.editQueued("C", PENDING)).toBe(true);
      preset.resolve({ id: "bot", name: "A", prompt: "preset", promptHash: "hash", icon: null });
      expect(await sending).toBe(true);
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ imagePaths: ["first.png"] }));
      expect(landing(PENDING, since)).toBeNull();
      expect(owner.isCurrent()).toBe(true);
      expect(draft.isCurrent()).toBe(false);
      expect(useChatStore.getState().drafts[PENDING]).toBe("edit me");
      expect(useChatStore.getState().composerAttachments[PENDING].images).toEqual(["edit.png"]);
    } finally {
      draft.release();
      owner.release();
      clearSelectedBot(WS, null, tab.engine);
    }
  });

  it("carries a pending chat's pictures onto the adopted native key", () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    routeRun(runId, PENDING);
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      bySession: { [PENDING]: { ...EMPTY_SESSION, streaming: true } },
      streamingByKey: { [PENDING]: true },
      composerAttachments: { [PENDING]: attachments(["/sandbox/a.png"]) },
    });

    handleEngineEvents([sessionEvent()], deps());

    const state = useChatStore.getState();
    expect(state.composerAttachments[NATIVE]?.images).toEqual(["/sandbox/a.png"]);
    expect(state.composerAttachments[PENDING]).toBeUndefined();
  });

  it("carries the pictures when the picker retargets a pending chat", () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      composerAttachments: { [PENDING]: attachments(["/sandbox/b.png"]) },
    });

    useChatStore.getState().setActiveEngine("codex");

    const target = sessionKey("codex", null, WS);
    const state = useChatStore.getState();
    expect(state.composerAttachments[target]?.images).toEqual(["/sandbox/b.png"]);
    expect(state.composerAttachments[PENDING]).toBeUndefined();
    expect(landing(PENDING, 0)).toBe(target);
  });

  it("retires only displaced uploads before forwarding the source across repeated retargets", () => {
    const source = { engine: "claude", sessionId: null, workspacePath: WS };
    const destination = { ...source, engine: "codex" };
    const target = sessionKey("codex", null, WS);
    useChatStore.setState({
      active: source, openTabs: [source, destination],
      drafts: { [PENDING]: "source", [target]: "" },
    });
    useChatStore.getState().setActiveEngine("codex");
    expect(landing(target, 0)).toBeNull();
    expect(landing(PENDING, 0)).toBe(target);
    const since = useChatStore.getState().composerAttachmentMoves.seq;
    useChatStore.getState().setActiveEngine("claude");
    expect(landing(target, 0)).toBeNull();
    expect(landing(PENDING, 0)).toBe(PENDING);
    expect(landing(PENDING, since)).toBeNull();
    expect(landing(target, since)).toBe(PENDING);
  });

  it("leaves outstanding uploads with their independent drafts on a focus switch", () => {
    const source = { engine: "claude", sessionId: null, workspacePath: WS };
    const target = sessionKey("codex", null, WS);
    useChatStore.setState({
      active: source, openTabs: [source],
      bySession: { [target]: { ...EMPTY_SESSION, rewindAttachments: true } },
    });
    useChatStore.getState().setActiveEngine("codex");
    expect(landing(PENDING, 0)).toBe(PENDING);
    expect(landing(target, 0)).toBe(target);
  });

  it("forwards a picture still being saved when the pending chat adopts its id", () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    routeRun(runId, PENDING);
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      bySession: { [PENDING]: { ...EMPTY_SESSION, streaming: true } },
      streamingByKey: { [PENDING]: true },
    });
    const since = useChatStore.getState().composerAttachmentMoves.seq;

    handleEngineEvents([sessionEvent()], deps());

    expect(landing(PENDING, since)).toBe(NATIVE);
  });

  it("forwards it when the send receipt carries the id as well", async () => {
    useChatStore.getState().startNewChat(WS);
    const since = useChatStore.getState().composerAttachmentMoves.seq;
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({
      runId: "run-receipt",
      sessionId: "s-7",
    });

    await useChatStore.getState().send("hi", []);

    expect(useChatStore.getState().active?.sessionId).toBe("s-7");
    expect(landing(PENDING, since)).toBe(sessionKey("claude", "s-7", WS));
  });

  it("records the adoption once when the session event beats the send receipt", async () => {
    useChatStore.getState().startNewChat(WS);
    let reply: (value: { runId: string; sessionId: string }) => void = () => {};
    vi.mocked(ipc.sendMessage).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          reply = resolve;
        }),
    );
    const sending = useChatStore.getState().send("hi", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalled());
    const requested = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId as string;

    handleEngineEvents(
      [{ runId: requested, sessionId: "s-1", engine: "claude", seq: 1, kind: "session", data: "s-1" }],
      deps(),
    );
    // The next new chat in this workspace reuses the pending key; a picture
    // pasted there now must not be pulled into s-1 by the late receipt.
    const since = useChatStore.getState().composerAttachmentMoves.seq;
    reply({ runId: requested, sessionId: "s-1" });
    await sending;

    expect(landing(PENDING, since)).toBe(PENDING);
  });

  it("hands pictures pasted with no tab open to the first new chat", () => {
    useChatStore.setState({
      composerAttachments: { "": attachments(["/sandbox/u.png"]) },
    });

    useChatStore.getState().startNewChat(WS);

    const state = useChatStore.getState();
    expect(state.composerAttachments[PENDING]?.images).toEqual(["/sandbox/u.png"]);
    expect(state.composerAttachments[""]).toBeUndefined();
  });

  it("merges them into a new chat that already holds pictures", () => {
    useChatStore.setState({
      composerAttachments: {
        "": attachments(["/sandbox/u.png"]),
        [PENDING]: attachments(["/sandbox/p.png"]),
      },
    });

    useChatStore.getState().startNewChat(WS);

    expect(useChatStore.getState().composerAttachments[PENDING]?.images).toEqual([
      "/sandbox/p.png",
      "/sandbox/u.png",
    ]);
  });

  it("forwards a no-tab paste still being saved only into the chat it opened", () => {
    const since = useChatStore.getState().composerAttachmentMoves.seq;
    useChatStore.getState().startNewChat(WS);
    expect(landing("", since)).toBe(PENDING);

    // With a tab already on screen the no-tab composer was not showing, so
    // a later ⌘N must not pull anything out of the unbound key.
    const other = "/tmp/other";
    const later = useChatStore.getState().composerAttachmentMoves.seq;
    useChatStore.getState().startNewChat(other);
    expect(landing("", later)).toBe("");
  });

  it("drops a pending chat's pictures with its workspace, even without a draft", async () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      workspaces: [{ id: "w1", path: WS } as never],
      composerAttachments: { [PENDING]: attachments(["/sandbox/x.png"]) },
    });

    await useChatStore.getState().removeWorkspace("w1");

    expect(useChatStore.getState().composerAttachments[PENDING]).toBeUndefined();
  });

  it("purges parked drafts and pending work only after successful workspace removal", async () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    const other = sessionKey("claude", null, WS + "-other");
    const bot = { id: "bot", name: "Bot", avatar: { type: "emoji" as const, value: "📝" } };
    const parked = {
      [PENDING]: { tab, draft: "private", attachments: attachments(["private.png"]), selectedBot: parkSelectedBot(bot) },
      [other]: { tab: { ...tab, workspacePath: WS + "-other" }, draft: "keep" },
    };
    const scope = { remembered: {}, resets: {}, overflowed: false };
    const contributions = {
      [`pending:claude:${WS}`]: scope,
      [`pending:codex:${WS}`]: scope,
      [`pending:claude:${WS}-other`]: scope,
    };
    useChatStore.setState({
      workspaces: [{ id: "w1", path: WS } as never],
      parkedPendingChats: parked,
      sessionContributions: contributions,
    });
    selectSelectedBot(WS, null, bot, "codex");
    const leases = [watchTab(PENDING), watchDraft(PENDING), watchSelectedBot(WS, null, "codex")];
    try {
      vi.mocked(ipc.removeWorkspace).mockRejectedValueOnce(new Error("still in use"));
      await useChatStore.getState().removeWorkspace("w1");
      expect(useChatStore.getState().actionError).toContain("still in use");
      expect(useChatStore.getState().parkedPendingChats).toEqual(parked);
      expect(useChatStore.getState().sessionContributions).toEqual(contributions);
      expect(leases.every((lease) => lease.isCurrent())).toBe(true);
      expect(landing(PENDING, 0)).toBe(PENDING);
      const refresh = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listWorkspaces>>>();
      vi.mocked(ipc.listWorkspaces).mockReturnValueOnce(refresh.promise);
      const removal = useChatStore.getState().removeWorkspace("w1");
      await vi.waitFor(() => expect(ipc.listWorkspaces).toHaveBeenCalledOnce());
      expect(useChatStore.getState().parkedPendingChats).toEqual({ [other]: parked[other] });
      expect(useChatStore.getState().sessionContributions).toEqual({ [`pending:claude:${WS}-other`]: scope });
      expect(leases.some((lease) => lease.isCurrent())).toBe(false);
      expect(getSelectedBot(WS, null, "codex")).toBeNull();
      expect(landing(PENDING, 0)).toBeNull();
      expect(landing(other, 0)).toBe(other);
      refresh.resolve([]);
      await removal;
      useChatStore.getState().startNewChat(WS, "claude");
      expect(useChatStore.getState().drafts[PENDING]).toBeUndefined();
      expect(useChatStore.getState().composerAttachments[PENDING]).toBeUndefined();
      expect(getSelectedBot(WS, null, "claude")).toBeNull();
    } finally {
      for (const lease of leases) lease.release();
    }
  });

  it("keeps each session's own pictures apart", () => {
    const tabA = { engine: "claude", sessionId: "s-1", workspacePath: WS };
    const tabB = { engine: "claude", sessionId: "s-2", workspacePath: WS };
    const keyB = sessionKey("claude", "s-2", WS);
    useChatStore.setState({
      openTabs: [tabA, tabB],
      active: tabA,
      composerAttachments: {
        [NATIVE]: attachments(["/sandbox/a.png"]),
        [keyB]: attachments(["/sandbox/b.png"]),
      },
    });

    // Switching the active tab must not move, merge or clear anything.
    useChatStore.getState().focusTab("claude", "s-2", WS);

    const state = useChatStore.getState();
    expect(state.active?.sessionId).toBe("s-2");
    expect(state.composerAttachments[NATIVE]?.images).toEqual(["/sandbox/a.png"]);
    expect(state.composerAttachments[keyB]?.images).toEqual(["/sandbox/b.png"]);
  });

  it("drops attachments when the session is archived", async () => {
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: WS };
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      sessions: [],
      bySession: { [NATIVE]: { ...EMPTY_SESSION } },
      composerAttachments: { [NATIVE]: attachments(["/sandbox/a.png"]) },
    });
    await useChatStore.getState().archiveSession({
      engine: "claude",
      sessionId: "s-1",
      workspacePath: WS,
    } as never);

    expect(useChatStore.getState().composerAttachments[NATIVE]).toBeUndefined();
    expect(landing(NATIVE, 0)).toBeNull();
  });

  it("keeps the history, draft and outstanding imports shared by another open workspace", async () => {
    const first = { engine: "claude", sessionId: "s-1", workspacePath: WS };
    const kept = { ...first, workspacePath: "/other" };
    const session = { ...EMPTY_SESSION };
    const pictures = attachments(["/sandbox/a.png"]);
    useChatStore.setState({
      openTabs: [first, kept], active: kept,
      workspaces: [{ id: "w1", name: "ws", path: WS, lastOpenedAt: null, sortOrder: null, groupId: null }],
      bySession: { [NATIVE]: session },
      drafts: { [NATIVE]: "keep" },
      composerAttachments: { [NATIVE]: pictures },
    });
    await useChatStore.getState().removeWorkspace("w1");
    const state = useChatStore.getState();
    expect(state.openTabs).toEqual([kept]);
    expect(state.bySession[NATIVE]).toBe(session);
    expect(state.drafts[NATIVE]).toBe("keep");
    expect(state.composerAttachments[NATIVE]).toBe(pictures);
    expect(landing(NATIVE, 0)).toBe(NATIVE);
  });

  it.each(["refreshEngines", "refreshSessions"] as const)(
    "retires external archives once during %s without disrupting other uploads",
    async (refresh) => {
      const session = {
        engine: "claude", sessionId: "s-1", workspacePath: WS, filePath: "", fileSize: 0,
        fileMtimeMs: 0, title: "", preview: "", createdAt: null, updatedAt: null,
        messageCount: 0, pinned: false, customTitle: null,
      };
      vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([session]).mockResolvedValueOnce([session]);
      useChatStore.setState({ composerAttachments: { [NATIVE]: attachments(["/sandbox/a.png"]) } });
      await useChatStore.getState()[refresh]();
      const once = useChatStore.getState().composerAttachmentMoves;
      expect(useChatStore.getState().composerAttachments[NATIVE]).toBeUndefined();
      expect(landing(NATIVE, 0)).toBeNull();
      expect(landing("codex/s-1", 0)).toBe("codex/s-1");
      await useChatStore.getState()[refresh]();
      expect(useChatStore.getState().composerAttachmentMoves).toBe(once);
      vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([]);
      await useChatStore.getState()[refresh]();
      expect(landing(NATIVE, 0)).toBeNull();
      expect(landing(NATIVE, once.seq)).toBe(NATIVE);
    },
  );
});

import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Message, SessionMeta } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { sha256Hex } from "@/lib/sha256";
import {
  clearSelectedBot,
  forgetBotSelection,
  freezeSelectedBotBlock,
  getSelectedBot,
  refreshBotBlocks,
  selectSelectedBot,
} from "@/features/bots/selected-bot";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { NO_ATTACHMENT_MOVES, resolveAttachmentKey } from "./store/attachments";
import { ownershipCountsForTests } from "./store/ownership";
import { sameTab, sessionKey } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";
import { REWIND_CONTEXT_ID } from "./store/rewind-context";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-r4", sessionId: null })),
    interruptSession: vi.fn(async () => true),
    previewRewindFork: vi.fn(async () => {
      throw "rewind_native_unavailable";
    }),
    forkSession: vi.fn(async (_engine: string, sessionId: string) => ({
      sourceSessionId: sessionId,
      sourceEngine: "codex",
      targetSessionId: "forked-session",
      atTip: false,
      keepRecords: 6,
      sourceTitle: "source",
    })),
    previewTurnFiles: vi.fn(async () => ({
      available: true, incomplete: false, otherRunning: false, files: [], conflicts: [],
    })),
    restoreTurnFiles: vi.fn(async () => ({ reverted: [], conflicts: [] })),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    listPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    loadRemoteSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    resolveEnabledBuiltInAgent: vi.fn(async () => null),
    closeIdleCodeBuddy: vi.fn(async () => {}),
    closeOmpSession: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const WS = "/tmp/ws-r4";
const SRC = "rewind-source-r4";

type EditRequest = Parameters<ReturnType<typeof useChatStore.getState>["requestRevert"]>[0];

function resetStore() {
  localStorage.clear();
  vi.clearAllMocks();
  vi.mocked(ipc.sendMessage).mockResolvedValue({ runId: "run-r4", sessionId: null });
  vi.mocked(ipc.previewRewindFork).mockRejectedValue("rewind_native_unavailable");
  vi.mocked(ipc.previewTurnFiles).mockResolvedValue({
    available: true, incomplete: false, otherRunning: false, files: [], conflicts: [],
  });
  vi.mocked(ipc.restoreTurnFiles).mockResolvedValue({ reverted: [], conflicts: [] });
  vi.mocked(ipc.loadSessionPage).mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });
  useChatStore.setState({
    initialized: false,
    openTabs: [],
    active: null,
    activeEngine: "omp",
    engines: [],
    sessions: [],
    workspaceDefaultEngines: {},
    unavailableNewChat: null,
    permission: "auto",
    models: {},
    providers: {},
    efforts: {},
    archivedSessionKeys: {},
    pendingPlanReviewsByKey: {},
    bySession: {},
    streamingByKey: {},
    retryingByKey: {},
    forkingByKey: {},
    pendingRevert: null,
    revertPreview: null,
    unseen: {},
    drafts: {},
    parkedPendingChats: {},
    composerAttachments: {},
    composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    restoredSessionKeys: {},
    createdSessionKeys: {},
    sessionContributions: {},
    pendingRuntimeSwitch: null,
    actionError: null,
  });
  for (const engine of ["omp", "codex", "claude"]) {
    clearSelectedBot(WS, null, engine);
    clearSelectedBot(WS, SRC, engine);
    clearSelectedBot(WS, "forked-session", engine);
  }
}

function openSource(engine: string, messages: Message[]) {
  const tab = { engine, sessionId: SRC, workspacePath: WS };
  const key = sessionKey(engine, SRC, WS);
  useChatStore.setState((s) => ({
    active: tab,
    activeEngine: engine,
    openTabs: [tab, ...s.openTabs.filter((t) => !sameTab(t, engine, SRC, WS))],
    sessions: [],
    bySession: { ...s.bySession, [key]: { ...EMPTY_SESSION, messages } },
  }));
  return tab;
}

function editRequest(engine: string, messages: Message[], text?: string, images: string[] = []): EditRequest {
  const target = messages.findLast((row) => row.role === "user")!;
  return {
    engine,
    sessionId: SRC,
    workspacePath: WS,
    mode: "edit",
    text: text ?? target.text,
    images,
    turnAnchor: {
      userTextSha256: sha256Hex(target.text),
      seqHint: target.seq,
      tailOccurrence: 0,
      ...(target.ts ? { transcriptTimestamp: target.ts } : {}),
    },
    forkAnchor: null,
  };
}

const twoTurnMessages = [
  { role: "user", seq: 1, text: "第一问", ts: "2026-12-19T00:00:00Z" },
  { role: "assistant", seq: 2, text: "第一答", ts: null },
  { role: "user", seq: 3, text: "第二问", ts: "2026-12-19T00:01:00Z" },
  { role: "assistant", seq: 4, text: "第二答", ts: null },
] as Message[];

beforeEach(resetStore);

describe("native edit ownership", () => {
  const state = useChatStore.getState;
  const target = "forked-session";
  const key = sessionKey("codex", target, WS);
  const files = ["one.txt", "two.txt", "three.txt"];
  const attachments = { images: ["new.png"], previews: {}, error: null };
  const bot = { id: "target-bot", name: "Target", avatar: { type: "emoji" as const, value: "T" } };

  async function preview() {
    const tab = openSource("codex", twoTurnMessages);
    vi.mocked(ipc.previewRewindFork).mockResolvedValueOnce("original-revision");
    vi.mocked(ipc.previewTurnFiles).mockResolvedValueOnce({
      available: true, files, conflicts: [], incomplete: false, otherRunning: false,
    });
    await state().requestRevert(editRequest("codex", twoTurnMessages, "old text", ["old.png"]));
    expect(state().revertPreview).toMatchObject({ context: { kind: "native" } });
    return tab;
  }

  async function startRestore() {
    const restore = Promise.withResolvers<Awaited<ReturnType<typeof ipc.restoreTurnFiles>>>();
    vi.mocked(ipc.restoreTurnFiles).mockReturnValueOnce(restore.promise);
    await preview();
    const confirmed = state().confirmPendingRevert();
    await vi.waitFor(() => expect(ipc.restoreTurnFiles).toHaveBeenCalledOnce());
    return { restore, confirmed };
  }

  function expectReleased() {
    expect(state().forkingByKey).toEqual({});
    expect(ownershipCountsForTests()).toEqual({ tabs: 0, drafts: 0 });
  }

  it.each(["success", "partial", "rejected"])("preserves the branch's new input, assistant and focus on %s", async (outcome) => {
    const { restore, confirmed } = await startRestore();
    await state().selectSession("codex", target, WS);
    state().setDraft(key, "new text");
    state().setComposerAttachments(key, attachments);
    selectSelectedBot(WS, target, bot, "codex");
    await state().selectSession("codex", "elsewhere", WS);
    const before = state();
    const seq = before.composerAttachmentMoves.seq;
    useChatStore.setState({ actionError: "newer warning" });
    if (outcome === "rejected") restore.reject(new Error("restore unavailable"));
    else if (outcome === "partial") restore.resolve({ reverted: files.slice(0, 2), conflicts: [files[2]] });
    else restore.resolve({ reverted: files, conflicts: [] });
    expect(await confirmed).toBeUndefined();
    expect(state().active).toBe(before.active);
    expect(state().openTabs).toEqual(before.openTabs);
    expect(state().drafts[key]).toBe("new text");
    expect(state().composerAttachments[key]).toEqual(attachments);
    expect(resolveAttachmentKey(state().composerAttachmentMoves, key, seq)).toBe(key);
    expect(getSelectedBot(WS, target, "codex")?.id).toBe(bot.id);
    expect(state().actionError).toContain("newer warning");
    expect(state().actionError).toContain(i18n.t("chat.revertTargetChanged"));
    if (outcome === "rejected") {
      expect(state().actionError).toContain("restore unavailable");
      expect(state().actionError).not.toContain(i18n.t("chat.revertAlreadyRestored", { count: 3 }));
    } else {
      expect(state().actionError).toContain(i18n.t("chat.revertAlreadyRestored", { count: outcome === "partial" ? 2 : 3 }));
      if (outcome === "partial") expect(state().actionError).toContain(i18n.t("chat.revertFileConflicts", { count: 1 }));
    }
    expectReleased();
  });

  it.each(["undo", "image", "assistant", "reopen", "upload", "busy"])("detects an independent %s while restoring", async (change) => {
    const { restore, confirmed } = await startRestore();
    if (change === "undo") {
      state().setDraft(key, "typed");
      state().setDraft(key, "");
    } else if (change === "image") state().setComposerAttachments(key, attachments);
    else if (change === "assistant") selectSelectedBot(WS, target, bot, "codex");
    else if (change === "busy") useChatStore.setState({ streamingByKey: { [key]: true } });
    else {
      await state().selectSession("codex", target, WS);
      if (change === "reopen") {
        state().closeTab("codex", target, WS);
        await state().selectSession("codex", target, WS);
      }
    }
    const before = state();
    const seq = before.composerAttachmentMoves.seq;
    restore.resolve({ reverted: files, conflicts: [] });
    expect(await confirmed).toBeUndefined();
    expect(state().active).toBe(before.active);
    expect(state().drafts).toEqual(before.drafts);
    expect(state().composerAttachments).toEqual(before.composerAttachments);
    if (change === "upload") {
      const landing = resolveAttachmentKey(state().composerAttachmentMoves, key, seq);
      expect(landing).toBe(key);
      state().setComposerAttachments(landing!, attachments);
      expect(state().composerAttachments[key].images).toEqual(["new.png"]);
    }
    expect(state().actionError).toContain(i18n.t("chat.revertTargetChanged"));
    expectReleased();
  });

  it.each(["open", "draft", "queue"])("does not start restoration if the fork already has its own %s", async (existing) => {
    await preview();
    if (existing === "open") await state().selectSession("codex", target, WS);
    if (existing === "draft") state().setDraft(key, "existing draft");
    if (existing === "queue") state().queueMessage("queued", [], undefined, { engine: "codex", sessionId: target, workspacePath: WS });
    const before = state();
    expect(await state().confirmPendingRevert()).toBeUndefined();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    expect(state().openTabs).toEqual(before.openTabs);
    expect(state().drafts).toEqual(before.drafts);
    expect(state().bySession[key]).toEqual(before.bySession[key]);
    expectReleased();
  });

  it("fills an untouched destination exactly once", async () => {
    const { restore, confirmed } = await startRestore();
    restore.resolve({ reverted: files, conflicts: [] });
    expect(await confirmed).toBe(key);
    expect(state().drafts[key]).toBe("old text");
    expect(state().composerAttachments[key].images).toEqual(["old.png"]);
    expect(state().active?.sessionId).toBe(target);
    expect(state().actionError).toBeNull();
    expectReleased();
  });

  it("retires the preview when a catalog scan archives its source, even if it reopens", async () => {
    const tab = await preview();
    vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([tab as SessionMeta]);
    await state().refreshSessions();
    expect(state().pendingRevert).toBeNull();
    expect(state().revertPreview).toBeNull();
    expectReleased();
    await state().refreshSessions();
    openSource("codex", twoTurnMessages);
    await state().confirmPendingRevert();
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
  });
});

describe("r4 draft and anchor regressions", () => {
  it.each(["bot", "continuation", "rewind marker", "attachment"] as const)(
    "keeps a destination owned only by its %s independent of a complete edit",
    async (owner) => {
      const source = { engine: "omp", sessionId: null, workspacePath: WS };
      const target = { ...source, engine: "codex", model: "target-model" };
      const from = sessionKey(source.engine, null, WS);
      const to = sessionKey(target.engine, null, WS);
      const role = { id: "source", name: "Source", avatar: { type: "emoji" as const, value: "🧭" } };
      selectSelectedBot(WS, null, role, source.engine);
      freezeSelectedBotBlock(WS, null, "SOURCE ROLE", source.engine);
      if (owner === "bot") {
        selectSelectedBot(WS, null, { ...role, id: "target" }, target.engine);
        freezeSelectedBotBlock(WS, null, "TARGET ROLE", target.engine);
      }
      const targetSession = {
        ...EMPTY_SESSION,
        continuation: owner === "continuation" ? "target summary" : undefined,
        rewindAttachments: owner === "rewind marker" || undefined,
      };
      useChatStore.setState({
        openTabs: [source, target], active: source,
        drafts: { [from]: "edited", [to]: "" },
        bySession: {
          [from]: { ...EMPTY_SESSION, continuation: "source summary", rewindAttachments: true },
          [to]: targetSession,
        },
        composerAttachments: {
          [from]: { images: ["source.png"], previews: {}, error: null },
          ...(owner === "attachment" && { [to]: { images: ["target.png"], previews: {}, error: null } }),
        },
      });
      const before = useChatStore.getState();
      before.setActiveEngine(target.engine);
      const after = useChatStore.getState();
      expect(after.active).toBe(target);
      expect(after.openTabs).toEqual([source, target]);
      expect(after.drafts).toEqual(before.drafts);
      expect(after.bySession).toEqual(before.bySession);
      expect(after.composerAttachments).toEqual(before.composerAttachments);
      expect(after.composerAttachmentMoves).toBe(before.composerAttachmentMoves);
      expect(after.pendingRuntimeSwitch).toBeNull();
      expect(getSelectedBot(WS, null, source.engine)?.block).toBe("SOURCE ROLE");
      expect(getSelectedBot(WS, null, target.engine)?.block).toBe(owner === "bot" ? "TARGET ROLE" : undefined);
      await after.send("target text", after.composerAttachments[to]?.images ?? [], undefined, target);
      const request = vi.mocked(ipc.sendMessage).mock.calls[0][0];
      expect(request).toMatchObject({
        engine: "codex", model: "target-model",
        prompt: owner === "bot" ? "target text\n\nTARGET ROLE" : "target text",
        imagePaths: owner === "attachment" ? ["target.png"] : null,
      });
      expect(JSON.stringify(request.promptContributions)).not.toContain("source summary");
    },
  );

  it.each([true, false])("launches a migrated edit with only destination settings (defaults present: %s)", async (defaults) => {
    const from = sessionKey("omp", null, WS);
    const to = sessionKey("codex", null, WS);
    const source = {
      engine: "omp", sessionId: null, workspacePath: WS,
      model: "source-tab", provider: "source-tab-provider", effort: "max" as const,
    };
    const history = { ...twoTurnMessages[1], effort: "max", model: "source-history" };
    useChatStore.setState({
      active: source, openTabs: [source],
      drafts: { [from]: "edited" },
      models: defaults ? { codex: "target-model" } : {},
      providers: defaults ? { codex: "target-provider" } : {},
      efforts: defaults ? { codex: "low" } : {},
      bySession: {
        [from]: {
          ...EMPTY_SESSION, continuation: "prior answer", rewindAttachments: true,
          messages: [history], requestedModel: "source-requested", reportedModel: "source-reported",
          activeModel: "source-active", activeEffort: "high", activeProvider: "source-provider",
        },
        ...(defaults && { [to]: { ...EMPTY_SESSION } }),
      },
    });
    useChatStore.getState().setActiveEngine("codex");
    const migrated = useChatStore.getState();
    expect(migrated.bySession[from]).toBeUndefined();
    expect(migrated.bySession[to].messages[0].text).toBe(history.text);
    expect(history.effort).toBe("max");
    expect(migrated.bySession[to]).toMatchObject({
      activeModel: null, requestedModel: null, reportedModel: null, activeProvider: null, activeEffort: null,
    });
    await migrated.send(migrated.drafts[to], []);
    expect(vi.mocked(ipc.sendMessage).mock.calls[0][0]).toMatchObject({
      engine: "codex", prompt: "edited",
      model: defaults ? "target-model" : null,
      providerId: defaults ? "target-provider" : null,
      effort: defaults ? "low" : null,
      promptContributions: [expect.objectContaining({ id: REWIND_CONTEXT_ID, content: "prior answer" })],
    });
  });

  it("keeps a closed destination draft isolated when an edited OMP summary switches to Codex", async () => {
    const ompPending = sessionKey("omp", null, WS);
    const codexPending = sessionKey("codex", null, WS);
    const codexAttachments = { images: ["codex-draft.png"], previews: {}, error: null };
    const ompAttachments = { images: ["omp-edit.png"], previews: {}, error: null };

    // Codex new-chat draft, then close its tab: the cached draft survives.
    useChatStore.getState().startNewChat(WS, "codex");
    useChatStore.getState().setDraft(codexPending, "Codex 正文");
    useChatStore.getState().setComposerAttachments(codexPending, codexAttachments);
    useChatStore.getState().closeTab("codex", null, WS);
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(useChatStore.getState().drafts[codexPending]).toBe("Codex 正文");

    // Edit the second turn of an OMP session with an image and confirm summary.
    openSource("omp", twoTurnMessages);
    await useChatStore.getState().requestRevert(
      editRequest("omp", twoTurnMessages, "OMP 编辑第二句", ["omp-edit.png"]),
    );
    expect(useChatStore.getState().revertPreview).toMatchObject({ context: { kind: "summary" } });
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().drafts[ompPending]).toBe("OMP 编辑第二句");
    expect(useChatStore.getState().composerAttachments[ompPending]).toEqual(ompAttachments);
    expect(useChatStore.getState().bySession[ompPending]?.continuation).toContain("第一答");

    // Switch to Codex: the closed Codex draft still owns its state.
    useChatStore.getState().setActiveEngine("codex");
    const switched = useChatStore.getState();
    const codexTab = switched.openTabs.find((t) => t.engine === "codex" && t.sessionId === null);
    const ompTab = switched.openTabs.find((t) => t.engine === "omp" && t.sessionId === null);
    expect(codexTab).toBeTruthy();
    expect(ompTab).toBeTruthy();
    expect(switched.active).toEqual(codexTab);
    expect(switched.drafts[codexPending]).toBe("Codex 正文");
    expect(switched.drafts[ompPending]).toBe("OMP 编辑第二句");
    expect(switched.composerAttachments[codexPending]).toEqual(codexAttachments);
    expect(switched.composerAttachments[ompPending]).toEqual(ompAttachments);
    expect(switched.bySession[codexPending]?.continuation).toBeUndefined();
    expect(switched.bySession[ompPending]?.continuation).toContain("第一答");

    // Codex request: only its own prompt and image, no OMP continuation.
    await useChatStore.getState().send(
      switched.drafts[codexPending],
      switched.composerAttachments[codexPending].images,
      undefined,
      codexTab!,
    );
    expect(vi.mocked(ipc.sendMessage).mock.calls[0][0]).toMatchObject({
      prompt: "Codex 正文",
      promptContributions: [],
      imagePaths: ["codex-draft.png"],
    });

    // OMP edit request keeps its own prompt, continuation, and image.
    vi.mocked(ipc.sendMessage).mockClear();
    await useChatStore.getState().send(
      switched.drafts[ompPending],
      switched.composerAttachments[ompPending].images,
      undefined,
      ompTab!,
    );
    const ompSent = vi.mocked(ipc.sendMessage).mock.calls[0][0];
    expect(ompSent).toMatchObject({
      prompt: "OMP 编辑第二句",
      imagePaths: ["omp-edit.png"],
    });
    expect(ompSent.promptContributions).toEqual([
      expect.objectContaining({ id: REWIND_CONTEXT_ID }),
    ]);
    expect(ompSent.promptContributions?.[0]?.content).toContain("第一答");
  });

  it("retires an in-flight pasted image when an ordinary OMP draft is parked for an edit", async () => {
    const ompPending = sessionKey("omp", null, WS);
    const landed = { images: ["ordinary-landed.png"], previews: {}, error: null };
    useChatStore.getState().startNewChat(WS, "omp");
    useChatStore.getState().setDraft(ompPending, "ordinary draft");
    useChatStore.getState().setComposerAttachments(ompPending, landed);
    const pasteStartedAt = useChatStore.getState().composerAttachmentMoves.seq;

    openSource("omp", twoTurnMessages);
    await useChatStore.getState().requestRevert(editRequest("omp", twoTurnMessages, "edited text"));
    await useChatStore.getState().confirmPendingRevert();

    expect(useChatStore.getState().parkedPendingChats[ompPending]).toMatchObject({
      draft: "ordinary draft",
      attachments: landed,
    });

    // A savePastedImage started before parking resolves after the edit took
    // over the pending key. It must not land in the edit composer.
    const landing = resolveAttachmentKey(
      useChatStore.getState().composerAttachmentMoves,
      ompPending,
      pasteStartedAt,
    );
    expect(landing).toBeNull();
    if (landing !== null) {
      const current = useChatStore.getState().composerAttachments[landing];
      useChatStore.getState().setComposerAttachments(landing, {
        images: [...(current?.images ?? []), "/sandbox/ordinary-paste.png"],
        previews: current?.previews ?? {},
        error: null,
      });
    }

    expect(useChatStore.getState().composerAttachments[ompPending]).toBeUndefined();
    await useChatStore.getState().send("edited text", []);
    const sent = vi.mocked(ipc.sendMessage).mock.calls.at(-1)?.[0];
    expect(sent).toMatchObject({ prompt: "edited text", imagePaths: null });
    expect(sent?.promptContributions).toEqual([
      expect.objectContaining({ id: REWIND_CONTEXT_ID }),
    ]);

    // A paste started after the edit still belongs to the edit composer.
    const afterEdit = useChatStore.getState().composerAttachmentMoves.seq;
    expect(resolveAttachmentKey(
      useChatStore.getState().composerAttachmentMoves,
      ompPending,
      afterEdit,
    )).toBe(ompPending);
  });

  it("parks the assistant that belongs to the draft when restoration finishes", async () => {
    const key = sessionKey("omp", null, WS);
    useChatStore.getState().startNewChat(WS, "omp");
    useChatStore.getState().setDraft(key, "ordinary");
    openSource("omp", twoTurnMessages);
    vi.mocked(ipc.previewTurnFiles).mockResolvedValueOnce({
      available: true, files: ["note"], conflicts: [], incomplete: false, otherRunning: false,
    });
    const wait = Promise.withResolvers<Awaited<ReturnType<typeof ipc.restoreTurnFiles>>>();
    vi.mocked(ipc.restoreTurnFiles).mockReturnValueOnce(wait.promise);
    await useChatStore.getState().requestRevert(editRequest("omp", twoTurnMessages));
    const applying = useChatStore.getState().confirmPendingRevert();
    expect(ipc.restoreTurnFiles).toHaveBeenCalledOnce();
    selectSelectedBot(WS, null, { id: "latest", name: "Latest", avatar: { type: "emoji", value: "A" } }, "omp");
    wait.resolve({ reverted: ["note"], conflicts: [] });
    await applying;
    expect(useChatStore.getState().parkedPendingChats[key]?.selectedBot?.read()?.id).toBe("latest");
    expect(getSelectedBot(WS, null, "omp")).toBeNull();
  });

  it.each(["delete", "refresh"])("keeps parked text and images but invalidates frozen instructions on %s", async (change) => {
    const state = useChatStore.getState;
    const key = sessionKey("omp", null, WS);
    state().startNewChat(WS, "omp");
    state().setDraft(key, "ordinary text");
    state().setComposerAttachments(key, { images: ["ordinary.png"], previews: {}, error: null });
    selectSelectedBot(WS, null, { id: "ordinary", name: "Ordinary", avatar: { type: "emoji", value: "O" } }, "omp");
    freezeSelectedBotBlock(WS, null, "frozen test instructions", "omp");
    openSource("omp", twoTurnMessages);
    await state().requestRevert(editRequest("omp", twoTurnMessages));
    await state().confirmPendingRevert();
    expect(state().parkedPendingChats[key].selectedBot?.read()?.block).toBe("frozen test instructions");
    if (change === "delete") forgetBotSelection("ordinary");
    else refreshBotBlocks("ordinary");
    state().closeTab("omp", null, WS);
    state().startNewChat(WS, "omp");
    expect(state().drafts[key]).toBe("ordinary text");
    expect(state().composerAttachments[key].images).toEqual(["ordinary.png"]);
    const restored = getSelectedBot(WS, null, "omp");
    if (change === "delete") expect(restored).toBeNull();
    expect(restored?.block).toBeUndefined();
    await state().send(state().drafts[key], state().composerAttachments[key].images);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(vi.mocked(ipc.sendMessage).mock.calls[0][0]).toMatchObject({ prompt: "ordinary text", imagePaths: ["ordinary.png"] });
    expect(JSON.stringify(vi.mocked(ipc.sendMessage).mock.calls)).not.toContain("frozen test instructions");
  });

  it("keeps a queue that arrived while the summary was waiting on file restoration", async () => {
    const key = sessionKey("omp", null, WS);
    useChatStore.getState().startNewChat(WS, "omp");
    const pending = useChatStore.getState().active!;
    openSource("omp", twoTurnMessages);
    vi.mocked(ipc.previewTurnFiles).mockResolvedValueOnce({
      available: true, files: ["note"], conflicts: [], incomplete: false, otherRunning: false,
    });
    const wait = Promise.withResolvers<Awaited<ReturnType<typeof ipc.restoreTurnFiles>>>();
    vi.mocked(ipc.restoreTurnFiles).mockReturnValueOnce(wait.promise);
    await useChatStore.getState().requestRevert(editRequest("omp", twoTurnMessages));
    const applying = useChatStore.getState().confirmPendingRevert();
    expect(ipc.restoreTurnFiles).toHaveBeenCalledOnce();
    useChatStore.getState().queueMessage("keep me", ["queued.png"], undefined, pending);
    wait.resolve({ reverted: ["note"], conflicts: [] });
    await applying;
    const state = useChatStore.getState();
    expect(state.bySession[key].queue).toMatchObject([{ text: "keep me", images: ["queued.png"] }]);
    expect(state.active?.sessionId).toBe(SRC);
    expect(state.forkingByKey).toEqual({});
    expect(state.actionError).toBeTruthy();
  });

  it("does not discard an ordinary queue when reusing its composer for a summary", async () => {
    const key = sessionKey("omp", null, WS);
    const queue = [{ id: "a", text: "keep me", queuedAt: 1, images: [] }];
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, queue } } });
    openSource("omp", twoTurnMessages);
    await useChatStore.getState().requestRevert(editRequest("omp", twoTurnMessages));
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().active?.sessionId).toBe(SRC);
    expect(useChatStore.getState().bySession[key].queue).toEqual(queue);
    expect(useChatStore.getState().actionError).toBeTruthy();
  });

  it("restores a parked ordinary draft when switching back from its migrated edit", async () => {
    const from = sessionKey("omp", null, WS);
    const to = sessionKey("codex", null, WS);
    useChatStore.getState().startNewChat(WS, "omp");
    useChatStore.getState().setDraft(from, "parked");
    useChatStore.getState().setComposerAttachments(from, { images: ["ordinary.png"], previews: {}, error: null });
    selectSelectedBot(WS, null, { id: "ordinary", name: "Ordinary", avatar: { type: "emoji", value: "🧭" } }, "omp");
    freezeSelectedBotBlock(WS, null, "ORDINARY ROLE", "omp");
    openSource("omp", twoTurnMessages);
    await useChatStore.getState().requestRevert(editRequest("omp", twoTurnMessages, "edited", ["edit.png"]));
    await useChatStore.getState().confirmPendingRevert();
    useChatStore.getState().setActiveEngine("codex");
    useChatStore.getState().setActiveEngine("omp");
    const state = useChatStore.getState();
    expect(state.parkedPendingChats[from]).toBeUndefined();
    expect(state.drafts).toEqual({ [from]: "parked", [to]: "edited" });
    expect(state.bySession[to].continuation).toContain("第一答");
    expect(state.composerAttachments[to].images).toEqual(["edit.png"]);
    expect(getSelectedBot(WS, null, "codex")).toBeNull();
    await state.send(state.drafts[from], state.composerAttachments[from].images);
    expect(vi.mocked(ipc.sendMessage).mock.calls[0][0]).toMatchObject({
      engine: "omp", prompt: "parked\n\nORDINARY ROLE", imagePaths: ["ordinary.png"], promptContributions: [],
    });
  });

  it("migrates the pinned assistant and frozen prompt across an engine switch and clears the source slot", async () => {
    const ompBot = { id: "omp-bot", name: "OMP", avatar: { type: "emoji" as const, value: "🧭" } };
    selectSelectedBot(WS, SRC, ompBot, "omp");
    freezeSelectedBotBlock(WS, SRC, "OMP PRIVATE ROLE", "omp");

    openSource("omp", twoTurnMessages);
    await useChatStore.getState().requestRevert(editRequest("omp", twoTurnMessages, "edited OMP text"));
    await useChatStore.getState().confirmPendingRevert();
    expect(getSelectedBot(WS, null, "omp")?.block).toBe("OMP PRIVATE ROLE");

    useChatStore.getState().setActiveEngine("codex");
    expect(getSelectedBot(WS, null, "codex")?.block).toBe("OMP PRIVATE ROLE");
    expect(getSelectedBot(WS, null, "omp")).toBeNull();

    // A fresh ordinary OMP chat must not inherit the migrated role prompt.
    useChatStore.getState().startNewChat(WS, "omp");
    expect(getSelectedBot(WS, null, "omp")).toBeNull();
    await useChatStore.getState().send("ordinary OMP question", []);
    const sent = vi.mocked(ipc.sendMessage).mock.calls.at(-1)?.[0];
    expect(sent).toMatchObject({ prompt: "ordinary OMP question", promptContributions: [] });
  });

  it("keeps the destination tab's own pinned bot when its draft owns the switch", async () => {
    const ompPending = sessionKey("omp", null, WS);
    const codexPending = sessionKey("codex", null, WS);
    const ompTab = { engine: "omp", sessionId: null, workspacePath: WS };
    const codexTab = { engine: "codex", sessionId: null, workspacePath: WS };
    selectSelectedBot(WS, null, { id: "omp-bot", name: "OMP", avatar: { type: "emoji", value: "🧭" } }, "omp");
    freezeSelectedBotBlock(WS, null, "OMP ROLE", "omp");
    selectSelectedBot(WS, null, { id: "codex-bot", name: "Codex", avatar: { type: "emoji", value: "🤖" } }, "codex");
    freezeSelectedBotBlock(WS, null, "CODEX ROLE", "codex");
    useChatStore.setState({
      openTabs: [ompTab, codexTab],
      active: ompTab,
      activeEngine: "omp",
      drafts: { [ompPending]: "OMP draft", [codexPending]: "Codex draft" },
      bySession: {
        [ompPending]: { ...EMPTY_SESSION, continuation: "OMP summary", rewindAttachments: true },
      },
    });

    useChatStore.getState().setActiveEngine("codex");

    expect(getSelectedBot(WS, null, "omp")?.block).toBe("OMP ROLE");
    expect(getSelectedBot(WS, null, "codex")?.block).toBe("CODEX ROLE");
    expect(useChatStore.getState().drafts[ompPending]).toBe("OMP draft");
    expect(useChatStore.getState().drafts[codexPending]).toBe("Codex draft");
    expect(useChatStore.getState().bySession[ompPending]?.continuation).toBe("OMP summary");
    expect(useChatStore.getState().bySession[codexPending]?.continuation).toBeUndefined();
  });

  it("locates the second of three repeated prompts when the first two share a timestamp", async () => {
    const T1 = "2026-12-19T00:01:00Z";
    const T2 = "2026-12-19T00:05:00Z";
    const repeated = [
      { role: "user", seq: 1, text: "continue", ts: T1 },
      { role: "assistant", seq: 2, text: "first answer", ts: null },
      { role: "user", seq: 3, text: "continue", ts: T1 },
      { role: "assistant", seq: 4, text: "second answer", ts: null },
      { role: "user", seq: 5, text: "continue", ts: T2 },
      { role: "assistant", seq: 6, text: "third answer", ts: null },
    ] as Message[];
    openSource("omp", repeated);
    await useChatStore.getState().requestRevert({
      ...editRequest("omp", repeated, "continue"),
      turnAnchor: {
        userTextSha256: sha256Hex("continue"),
        seqHint: 3,
        tailOccurrence: 1,
        transcriptTimestamp: T1,
      },
    });

    const preview = useChatStore.getState().revertPreview;
    expect(preview).toMatchObject({ context: { kind: "summary" } });
    const context = (preview as {
      context: { kind: "summary"; messages: Message[]; continuation: string };
    }).context;
    expect(context.messages.map((row) => row.text)).toEqual(["continue", "first answer"]);
    expect(context.continuation).toContain("first answer");
    expect(context.continuation).not.toContain("second answer");
  });

  it("returns a refresh error instead of guessing when repeated prompts stay ambiguous", async () => {
    const T1 = "2026-12-19T00:01:00Z";
    const T2 = "2026-12-19T00:05:00Z";
    const repeated = [
      { role: "user", seq: 2, text: "continue", ts: T1 },
      { role: "assistant", seq: 3, text: "first answer", ts: null },
      { role: "user", seq: 4, text: "continue", ts: T1 },
      { role: "assistant", seq: 5, text: "second answer", ts: null },
      { role: "user", seq: 6, text: "continue", ts: T2 },
      { role: "assistant", seq: 7, text: "third answer", ts: null },
    ] as Message[];
    openSource("omp", repeated);
    await useChatStore.getState().requestRevert({
      ...editRequest("omp", repeated, "continue"),
      turnAnchor: {
        userTextSha256: sha256Hex("continue"),
        seqHint: 3,
        tailOccurrence: 0,
        transcriptTimestamp: T1,
      },
    });

    expect(useChatStore.getState().revertPreview).toEqual({
      error: "rewind_source_changed: selected turn is ambiguous; refresh the conversation and try again",
    });
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().active?.sessionId).toBe(SRC);
    expect(useChatStore.getState().drafts[sessionKey("omp", null, WS)]).toBeUndefined();
  });

  it.each(["codex", "omp"])("loads earlier pages to find the previous turn on %s", async (engine) => {
    const firstQuestion = { role: "user", seq: 1, text: "first question", ts: "2026-12-19T00:00:00Z" } as Message;
    const firstAnswer = { role: "assistant", seq: 2, text: "first answer", ts: null } as Message;
    const secondQuestion = { role: "user", seq: 3, text: "second question", ts: "2026-12-19T00:01:00Z" } as Message;
    const secondAnswer = { role: "assistant", seq: 4, text: "second answer", ts: null } as Message;
    vi.mocked(ipc.loadSessionPage).mockImplementation(async (_engine, _sessionId, _limit, before) => {
      if (before === 2) return { messages: [firstAnswer], nextBefore: 1, subagentHistory: [] };
      if (before === 1) return { messages: [firstQuestion], nextBefore: null, subagentHistory: [] };
      return { messages: [], nextBefore: null, subagentHistory: [] };
    });

    const tab = { engine, sessionId: SRC, workspacePath: WS };
    const key = sessionKey(engine, SRC, WS);
    useChatStore.setState({
      active: tab,
      activeEngine: engine,
      openTabs: [tab],
      sessions: [],
      bySession: { [key]: { ...EMPTY_SESSION, messages: [secondQuestion, secondAnswer], nextBefore: 2 } },
    });

    await useChatStore.getState().requestRevert({
      engine,
      sessionId: SRC,
      workspacePath: WS,
      mode: "edit",
      text: "second question",
      images: [],
      turnAnchor: {
        userTextSha256: sha256Hex("second question"),
        seqHint: 3,
        tailOccurrence: 0,
        transcriptTimestamp: "2026-12-19T00:01:00Z",
      },
      forkAnchor: null,
    });

    expect(ipc.loadSessionPage).toHaveBeenCalledWith(engine, SRC, expect.any(Number), 2);
    expect(ipc.loadSessionPage).toHaveBeenCalledWith(engine, SRC, expect.any(Number), 1);
    if (engine === "codex") {
      expect(ipc.previewRewindFork).toHaveBeenCalledWith(
        "codex",
        SRC,
        expect.objectContaining({ userTextSha256: sha256Hex("first question") }),
      );
    }
    expect(useChatStore.getState().revertPreview).toMatchObject({
      context: {
        kind: "summary",
        messages: [firstQuestion, firstAnswer],
        continuation: expect.stringContaining("first answer"),
      },
    });

    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().bySession[sessionKey(engine, null, WS)]?.continuation)
      .toContain("first answer");
  });
});

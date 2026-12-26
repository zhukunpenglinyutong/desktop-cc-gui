import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { clearSelectedBot, freezeSelectedBotBlock, getSelectedBot, selectSelectedBot, selectionLeaseCountForTests } from "@/features/bots/selected-bot";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { ChatConversation } from "./components/ChatConversation";
import { useChatStore } from "./store";
import { NO_ATTACHMENT_MOVES } from "./store/attachments";
import { ownershipCountsForTests } from "./store/ownership";
import { sessionKey, type ActiveSession } from "./store/persistence";
import { promptFits } from "./store/rewind-context";
import { EMPTY_SESSION } from "./store/stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    resolveEnabledBuiltInAgent: vi.fn(),
    savePastedImage: vi.fn(async () => "/sandbox/paste-a.png"),
    importAttachments: vi.fn(async (paths: string[]) => paths),
    readFile: vi.fn(async () => ({ kind: "other" })),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    rememberSessionProvider: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({
      messages: [],
      nextBefore: null,
      subagentHistory: [],
    })),
    loadRemoteSessionPage: vi.fn(async () => ({
      messages: [],
      nextBefore: null,
      subagentHistory: [],
    })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    listPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    rescanSessions: vi.fn(async () => {}),
    interruptSession: vi.fn(async () => true),
    archiveSession: vi.fn(async () => {}),
    restoreSession: vi.fn(async () => {}),
    deleteSession: vi.fn(async () => {}),
    deleteRemoteSession: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));
vi.mock("react-router-dom", () => ({ useNavigate: () => vi.fn() }));
vi.mock("@/features/plugins/runtime/loader", () => ({
  notePluginRenderOk: vi.fn(),
  reportPluginCrash: vi.fn(),
}));
vi.mock("@/components/application/ai-chat/cli-menu", () => ({ CliMenu: () => null }));
vi.mock("@/components/application/ai-chat/add-menu", () => ({ AddMenu: () => null }));
vi.mock("@/components/application/ai-chat/permission-menu", () => ({
  PermissionMenu: () => null,
}));
vi.mock("@/features/chat/components/use-branch-switcher", () => ({
  useBranchSwitcher: () => ({}),
}));
vi.mock("@/features/chat/components/use-engine-models", () => ({
  useEngineModels: () => ({
    catalogs: {},
    modelsByEngine: {},
    channelsByEngine: {},
    pendingEngines: {},
    refresh: vi.fn(),
  }),
}));
vi.mock("@/features/chat/components/MessageTimeline", () => ({
  MessageTimeline: () => <div data-testid="timeline" />,
}));

// The composer footer is the seam the bug was reported at: the chips it paints
// come from the conversation's attachment state, so the test captures that
// state per render instead of mounting the real (heavy) composer.
const footerState = vi.hoisted(() => ({
  images: [] as string[],
  draft: "",
  onSubmit: null as null | ((draft: string) => void),
  onPasteImages: null as null | ((files: File[]) => void),
  onEditQueued: null as null | ((id: string) => void),
}));
vi.mock("@/features/chat/components/ConversationFooter", () => ({
  ConversationFooter: ({
    images,
    draft,
    onSubmit,
    onPasteImages,
    onEditQueued,
  }: {
    images: string[];
    draft: string;
    onSubmit: (draft: string) => void;
    onPasteImages: (files: File[]) => void;
    onEditQueued: (id: string) => void;
  }) => {
    footerState.images = images;
    footerState.draft = draft;
    footerState.onSubmit = onSubmit;
    footerState.onPasteImages = onPasteImages;
    footerState.onEditQueued = onEditQueued;
    return <div data-testid="footer" />;
  },
}));

const WS = "/tmp/ws";
const A: ActiveSession = { engine: "claude", sessionId: "s-a", workspacePath: WS };
const B: ActiveSession = { engine: "claude", sessionId: "s-b", workspacePath: WS };
const KEY_A = sessionKey(A.engine, A.sessionId, A.workspacePath);
const KEY_B = sessionKey(B.engine, B.sessionId, B.workspacePath);

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

describe("composer attachments are scoped to their session", () => {
  let container: HTMLDivElement;
  let root: Root;
  const composerRef = { current: null };

  /** Tab switch with the same ChatConversation instance, exactly how
   *  SplitLayout hands a different `active` to one mounted conversation. */
  function render(active: ActiveSession | null) {
    act(() =>
      root.render(
        <ChatConversation
          active={active}
          engines={[]}
          workspaces={[]}
          startNewChat={vi.fn()}
          composerInputRef={composerRef as never}
        />,
      ),
    );
  }

  /** Paste one PNG and let the whole chain settle inside act: FileReader →
   *  savePastedImage → store write → conversation re-render. */
  async function pastePng() {
    const file = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], "shot.png", {
      type: "image/png",
    });
    await act(async () => {
      footerState.onPasteImages?.([file]);
      for (let i = 0; i < 20 && footerState.images.length === 0; i++) {
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
    });
    expect(footerState.images).toHaveLength(1);
  }

  it("preserves typed text and pictures when a queued edit is blocked", () => {
    const item = { id: "q", text: "queued text", images: ["queued.png"], queuedAt: 0 };
    useChatStore.setState((s) => ({
      bySession: { ...s.bySession, [KEY_A]: { ...EMPTY_SESSION, queue: [item] } },
      drafts: { [KEY_A]: "already typing" },
      composerAttachments: { [KEY_A]: { images: ["mine.png"], previews: {}, error: null } },
    }));
    render(A);
    act(() => footerState.onEditQueued?.(item.id));
    const state = useChatStore.getState();
    expect(state.drafts[KEY_A]).toBe("already typing");
    expect(state.composerAttachments[KEY_A].images).toEqual(["mine.png"]);
    expect(state.bySession[KEY_A].queue).toEqual([item]);
    expect(state.bySession[KEY_A].error).toBeTruthy();

    act(() => {
      state.setDraft(KEY_A, "");
      state.setComposerAttachments(KEY_A, null);
      footerState.onEditQueued?.(item.id);
    });
    expect(footerState.draft).toBe("queued text");
    expect(footerState.images).toEqual(["queued.png"]);
    expect(useChatStore.getState().bySession[KEY_A].queue).toEqual([]);
  });

  it("retires the previous paste when a queued item replaces the draft", async () => {
    const save = Promise.withResolvers<string>();
    vi.mocked(ipc.savePastedImage).mockReturnValueOnce(save.promise);
    useChatStore.getState().queueMessage("queued", []);
    render(A);
    await act(async () => {
      footerState.onPasteImages?.([new File(["data"], "old.png", { type: "image/png" })]);
      await vi.waitFor(() => expect(ipc.savePastedImage).toHaveBeenCalledOnce());
      footerState.onEditQueued?.(useChatStore.getState().bySession[KEY_A].queue[0].id);
      save.resolve("old.png");
    });
    expect(footerState.draft).toBe("queued");
    expect(footerState.images).toEqual([]);
    await act(async () => footerState.onSubmit?.(footerState.draft));
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      prompt: "queued", imagePaths: null,
    }));
  });

  it("shows a warning on the conversation that sent reduced images", () => {
    useChatStore.setState((s) => ({ bySession: {
      ...s.bySession, [KEY_A]: { ...EMPTY_SESSION, adjustedImages: 2 },
    } }));
    render(A);
    expect(container.querySelector('[role="status"]')?.textContent).toContain("2");
    render(B);
    expect(container.querySelector('[role="status"]')?.textContent ?? "").not.toContain("2");
  });

  it("sends an ordinary 512 KiB prompt without applying rewind limits", async () => {
    const draft = "x".repeat(512 * 1024);
    const images = Array.from({ length: 9 }, (_, i) => `ordinary-${i}.png`);
    useChatStore.setState({
      drafts: { [KEY_A]: draft },
      composerAttachments: { [KEY_A]: { images, previews: {}, error: null } },
    });
    render(A);
    await act(async () => footerState.onSubmit?.(draft));
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    const request = vi.mocked(ipc.sendMessage).mock.calls[0][0];
    expect(request.prompt).toBe(draft);
    expect(request.imagePaths).toEqual(images);
    expect(footerState.draft).toBe("");
    expect(footerState.images).toEqual([]);
  });

  it.each(["text", "images"])("retains a rewind draft with excessive %s", async (overflow) => {
    const draft = overflow === "text" ? "汉".repeat(22 * 1024) : "retry";
    const images = Array.from({ length: overflow === "images" ? 9 : 1 }, (_, i) => `edit-${i}.png`);
    useChatStore.setState({
      bySession: { [KEY_A]: { ...EMPTY_SESSION, rewindAttachments: true } },
      drafts: { [KEY_A]: draft },
      composerAttachments: { [KEY_A]: { images, previews: {}, error: null } },
    });
    render(A);
    await act(async () => footerState.onSubmit?.(draft));
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[KEY_A].error).toBe(
      i18n.t(overflow === "text" ? "chat.promptTooLarge" : "chat.sendImagesTooLarge"),
    );
    expect(footerState.draft).toBe(draft);
    expect(footerState.images).toEqual(images);
  });

  it.each(["reopen", "draft", "restore", "images", "assistant", "focus"])(
    "rechecks direct submission ownership after %s during preset resolution",
    async (change) => {
      const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
      vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
      const bot = { id: "bot", name: "Bot", avatar: { type: "emoji", value: "A" }, source: "builtIn" } as const;
      selectSelectedBot(WS, A.sessionId, bot);
      const attachment = { images: ["one.png"], previews: {}, error: null };
      useChatStore.setState({
        drafts: { [KEY_A]: "original", [KEY_B]: "other" },
        composerAttachments: { [KEY_A]: attachment },
      });
      render(A);
      act(() => footerState.onSubmit?.("original"));
      expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce();
      await act(async () => {
        const chat = useChatStore.getState();
        if (change === "reopen") {
          chat.closeTab(A.engine, A.sessionId, WS);
          chat.focusTab(A.engine, A.sessionId, WS);
        } else if (change === "draft" || change === "restore") {
          chat.setDraft(KEY_A, "replacement");
          if (change === "restore") chat.setDraft(KEY_A, "original");
        } else if (change === "images") {
          chat.setComposerAttachments(KEY_A, { ...attachment, images: ["two.png"] });
        } else if (change === "assistant") {
          selectSelectedBot(WS, A.sessionId, { ...bot, id: "other" });
          selectSelectedBot(WS, A.sessionId, bot);
        } else {
          useChatStore.setState({ active: B });
        }
        pending.resolve({ id: "bot", name: "Bot", icon: null, prompt: "role", promptHash: "hash" });
      });
      const state = useChatStore.getState();
      expect(state.drafts[KEY_B]).toBe("other");
      expect(ownershipCountsForTests()).toEqual({ tabs: 0, drafts: 0 });
      expect(selectionLeaseCountForTests()).toBe(0);
      if (change === "focus") {
        expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
          sessionId: A.sessionId, prompt: expect.stringContaining("original"), imagePaths: attachment.images,
        }));
        expect(state.drafts[KEY_A]).toBe("");
        expect(state.active).toBe(B);
      } else {
        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(getSelectedBot(WS, A.sessionId)?.block).toBeUndefined();
        expect(state.drafts[KEY_A]).toBe(change === "draft" ? "replacement" : "original");
        expect(state.composerAttachments[KEY_A]?.images).toEqual(change === "images" ? ["two.png"] : attachment.images);
        expect(state.bySession[KEY_A].messages).toEqual([]);
      }
    },
  );

  it("allows the reopened tab to submit while the old preset is still pending", async () => {
    const stale = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    const fresh = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(stale.promise).mockReturnValueOnce(fresh.promise);
    selectSelectedBot(WS, A.sessionId, {
      id: "bot", name: "Bot", avatar: { type: "emoji", value: "A" }, source: "builtIn",
    });
    useChatStore.getState().setDraft(KEY_A, "original");
    render(A);
    act(() => footerState.onSubmit?.("original"));
    await act(async () => {
      const chat = useChatStore.getState();
      chat.closeTab(A.engine, A.sessionId, WS);
      chat.focusTab(A.engine, A.sessionId, WS);
      chat.setDraft(KEY_A, "fresh");
    });
    act(() => footerState.onSubmit?.("fresh"));
    const resolved = { id: "bot", name: "Bot", icon: null, prompt: "new role", promptHash: "hash" };
    await act(async () => stale.resolve({ ...resolved, prompt: "old role" }));
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    await act(async () => fresh.resolve(resolved));
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      prompt: expect.stringMatching(/^fresh[\s\S]*new role/),
    }));
    expect(ownershipCountsForTests()).toEqual({ tabs: 0, drafts: 0 });
    expect(selectionLeaseCountForTests()).toBe(0);
  });

  it("returns the submitted text and pictures when the host rejects the image budget", async () => {
    const draft = "try smaller pictures";
    const images = ["original.png"];
    useChatStore.setState({
      bySession: { [KEY_A]: { ...EMPTY_SESSION, rewindAttachments: true } },
      drafts: { [KEY_A]: draft },
      composerAttachments: { [KEY_A]: { images, previews: {}, error: null } },
    });
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("send_images_too_large"));
    render(A);
    await act(async () => footerState.onSubmit?.(draft));
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(useChatStore.getState().bySession[KEY_A]).toMatchObject({
      messages: [], error: i18n.t("chat.sendImagesTooLarge"), rewindAttachments: true,
    });
    expect(footerState.draft).toBe(draft);
    expect(footerState.images).toEqual(images);
  });

  it("keeps a draft and its images when the assistant preset makes the send too large", async () => {
    const draft = "x".repeat(61 * 1024);
    const botBlock = "y".repeat(4 * 1024);
    const images = ["draft.png"];
    expect(promptFits(draft)).toBe(true);
    expect(promptFits(`${draft}\n\n${botBlock}`)).toBe(false);
    selectSelectedBot(WS, A.sessionId, {
      id: "large-preset",
      name: "Preset",
      avatar: { type: "emoji", value: "🎨" },
      source: "builtIn",
    });
    freezeSelectedBotBlock(WS, A.sessionId, botBlock);
    useChatStore.setState({
      drafts: { [KEY_A]: draft },
      composerAttachments: { [KEY_A]: { images, previews: {}, error: null } },
    });
    render(A);
    await act(async () => footerState.onSubmit?.(draft));
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[KEY_A].error).toBe(i18n.t("chat.promptTooLarge"));
    expect(footerState.draft).toBe(draft);
    expect(footerState.images).toEqual(images);
  });

  it("keeps accepted text and images in the failed timeline row and retries that row", async () => {
    const draft = "正文需要能从失败消息重试";
    const images = ["/sandbox/failed-send.png"];
    useChatStore.setState({
      drafts: { [KEY_A]: draft },
      composerAttachments: { [KEY_A]: { images, previews: {}, error: null } },
    });
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("IPC launch rejected"));
    render(A);

    await act(async () => {
      footerState.onSubmit?.(draft);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      await vi.waitFor(() => expect(useChatStore.getState().bySession[KEY_A]?.error).toBe("Error: IPC launch rejected"));
    });

    const failedState = useChatStore.getState();
    const failedMessage = failedState.bySession[KEY_A].messages.findLast((row) => row.role === "user");
    expect(failedState.drafts[KEY_A]).toBe("");
    expect(failedState.composerAttachments[KEY_A]?.images ?? []).toEqual([]);
    expect(failedMessage).toMatchObject({ role: "user", text: draft, images });

    await act(async () => {
      await useChatStore.getState().resendLastUser(KEY_A);
    });

    expect(ipc.sendMessage).toHaveBeenNthCalledWith(2, expect.objectContaining({
      prompt: failedMessage!.text,
      imagePaths: images,
    }));
    expect(useChatStore.getState().bySession[KEY_A].messages.filter((row) => row.role === "user")).toHaveLength(2);
  });

  it("keeps reserved rewind markers out of ordinary plugin contributions", async () => {
    const dispose = registerTurnHooks("test.reserved-contribution", {
      beforeTurn: () => ({
        promptContributions: [
          "ccgui:rewind-attachments", "ccgui:reverted-context",
          // Runtime hooks can supply a non-primitive that serializes as a reserved ID.
          Object("ccgui:rewind-attachments") as string,
        ].map(id => ({
          id, content: "plugin note", placement: "request-tail" as const,
          visibility: "internal" as const, persistence: "turn" as const,
        })),
      }),
    });
    try {
      const draft = "x".repeat(512 * 1024);
      useChatStore.setState({ drafts: { [KEY_A]: draft } });
      render(A);
      await act(async () => footerState.onSubmit?.(draft));
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        prompt: draft, promptContributions: [],
      }));
    } finally {
      dispose();
    }
  });

  it("sends a valid visible prompt with a separately budgeted plugin contribution", async () => {
    const draft = "u".repeat(60 * 1024);
    const contribution = "p".repeat(10 * 1024);
    expect(promptFits(draft)).toBe(true);
    expect(draft.length + contribution.length).toBeGreaterThan(64 * 1024);

    const dispose = registerTurnHooks("test.send-size-contribution", {
      beforeTurn: () => ({
        promptContributions: [{
          id: "test:large-contribution",
          content: contribution,
          placement: "request-tail",
          visibility: "internal",
          persistence: "turn",
        }],
      }),
    });
    try {
      render(A);
      await act(async () => {
        footerState.onSubmit?.(draft);
        await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      });

      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
        prompt: draft,
        promptContributions: expect.arrayContaining([
          expect.objectContaining({ id: "test:large-contribution", content: contribution }),
        ]),
      }));
    } finally {
      dispose();
    }
  });

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    footerState.images = [];
    footerState.draft = "";
    footerState.onPasteImages = null;
    useChatStore.setState({
      active: A,
      openTabs: [A, B],
      streamingByKey: {},
      forkingByKey: {},
      bySession: {
        [KEY_A]: { ...EMPTY_SESSION },
        [KEY_B]: { ...EMPTY_SESSION },
      },
      drafts: {},
      composerAttachments: {},
      composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    clearSelectedBot(WS, A.sessionId);
    container.remove();
    useChatStore.setState({
      active: null,
      openTabs: [],
      bySession: {},
      drafts: {},
      composerAttachments: {},
      composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    });
  });

  it("does not carry a pasted image into another session", async () => {
    render(A);
    await pastePng();
    expect(footerState.images).toEqual(["/sandbox/paste-a.png"]);

    render(B);
    expect(footerState.images).toEqual([]);
  });

  it("keeps each session's own attachments when switching back and forth", async () => {
    render(A);
    await pastePng();

    render(B);
    expect(footerState.images).toEqual([]);

    render(A);
    expect(footerState.images).toEqual(["/sandbox/paste-a.png"]);
  });

  it("hands a picture pasted with no tab open to the first new chat", async () => {
    // Like the unbound draft: the composer stays editable with no tab, and
    // what the user pasted there belongs to the session they open next.
    useChatStore.setState({ active: null, openTabs: [], activeEngine: "claude" });
    render(null);
    await pastePng();

    act(() => useChatStore.getState().startNewChat(WS));
    const opened = useChatStore.getState().active;
    expect(opened?.sessionId).toBeNull();
    render(opened!);

    expect(footerState.images).toEqual(["/sandbox/paste-a.png"]);
  });

  it("keeps the text draft isolated the same way (baseline)", async () => {
    render(A);
    act(() => useChatStore.getState().setDraft(KEY_A, "A 的草稿"));

    render(B);
    expect(footerState.draft).toBe("");

    render(A);
    expect(footerState.draft).toBe("A 的草稿");
  });
});

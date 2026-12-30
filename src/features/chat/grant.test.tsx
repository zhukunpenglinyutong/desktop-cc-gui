import { engine, sendIpc } from "./chat-ipc-test-fixture";
import { deps } from "./chat-turn-test-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { GrantCard } from "./components/GrantCard";
import { useComposerActions } from "./components/use-composer-actions";
import { buildBotBlock } from "./components/agent-block";
import { deletePrompt, getPromptPasteRecovery, recordPrompt } from "./prompt-history";
import { restorePastedText } from "./pasted-text-draft";
import { clearSelectedBot, freezeSelectedBotBlock, selectSelectedBot } from "@/features/bots/selected-bot";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    ...sendIpc(),
    computerUseSetActive: vi.fn(async () => {}),
    recordAcceptedInternalFrames: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    grantScope: vi.fn(async () => "/data"),
    grantRoot: vi.fn(async () => {}),
  },
}));
// Desktop branch: jsdom has no __TAURI_INTERNALS__ (isWeb true by default),
// so pin the desktop value the allow-button assertions below expect. The web
// branch lives in grant.web.test.tsx.
vi.mock("@/lib/transport", () => ({ isWeb: false }));

const KEY = sessionKey("claude", "s-1", "/tmp/ws");

function denialEvent(path: string | null, message = "") {
  return {
    runId: "run-1",
    sessionId: "s-1",
    engine: "claude",
    seq: 1,
    kind: "permission_denied" as const,
    data: { tool: "Read", path, message },
  };
}

function grantRows() {
  return (useChatStore.getState().bySession[KEY]?.messages ?? []).filter(
    (m) => m.role === "grant",
  );
}

describe("permission denial grant flow", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    useChatStore.setState({
      openTabs: [],
      active: null,
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          messages: [
            { seq: 1, role: "user", text: "读一下那个文件", ts: null },
          ],
        },
      },
      streamingByKey: {},
    });
  });

  it("a denial event appends one pending grant card with the denied path", async () => {
    handleEngineEvents(
      [denialEvent("/data/secrets/key.pem", "Claude requested permissions...")],
      deps(),
    );
    const rows = grantRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].path).toBe("/data/secrets/key.pem");
    expect(rows[0].grant?.status).toBe("pending");
    // grant_scope preview fills in the directory asynchronously.
    await vi.waitFor(() =>
      expect(grantRows()[0].grant?.dir).toBe("/data"),
    );
  });

  it("tool_result and result-event duplicates collapse into one card", () => {
    handleEngineEvents(
      [denialEvent("/data/x"), denialEvent("/data/x")],
      deps(),
    );
    expect(grantRows()).toHaveLength(1);
  });

  it("accept persists the grant via grant_root and flips the card", async () => {
    handleEngineEvents([denialEvent("/data/x")], deps());
    const seq = grantRows()[0].seq;
    await useChatStore.getState().respondToGrant(KEY, seq, true);
    expect(vi.mocked(ipc.grantRoot)).toHaveBeenCalledWith("/data/x");
    expect(grantRows()[0].grant?.status).toBe("granted");
  });

  it("decline marks the card without touching the backend", async () => {
    handleEngineEvents([denialEvent("/data/x")], deps());
    const seq = grantRows()[0].seq;
    await useChatStore.getState().respondToGrant(KEY, seq, false);
    expect(vi.mocked(ipc.grantRoot)).not.toHaveBeenCalled();
    expect(grantRows()[0].grant?.status).toBe("declined");
    // A declined card must not block a fresh card for the same path.
    handleEngineEvents([denialEvent("/data/x")], deps());
    expect(grantRows()).toHaveLength(2);
  });

  it("resendLastUser re-sends the last user message once granted", async () => {
    handleEngineEvents([denialEvent("/data/x")], deps());
    await useChatStore
      .getState()
      .respondToGrant(KEY, grantRows()[0].seq, true);
    useChatStore.setState({
      active: { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" },
    });
    await useChatStore.getState().resendLastUser(KEY);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "读一下那个文件" }),
    );
  });

  it("keeps user spacing on inline fallback and Undo after a recalled paste retry fails", async () => {
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" };
    const mention = "@/home/pasted-texts/paste-00000000-0000-0000-0000-000000000008.txt";
    const original = "你好😀".repeat(1400);
    recordPrompt("abc " + mention + " ", { [mention]: { inserted: " " + mention + " ", original } });
    const pastedTexts = getPromptPasteRecovery("abc " + mention)!;
    const edited = "abc " + mention + " again";
    const get = useChatStore.getState;
    useChatStore.setState({ active: tab, openTabs: [tab] });
    await get().send(edited, [], { pastedTexts });
    useChatStore.setState(s => ({
      streamingByKey: {}, composerAttachments: {},
      bySession: { ...s.bySession, [KEY]: { ...s.bySession[KEY], streaming: false } },
    }));
    const send = vi.mocked(ipc.sendMessage);
    send.mockRejectedValueOnce(Error("launch refused"));
    expect(await get().resendLastUser(KEY)).toBe(false);
    expect(send).toHaveBeenCalledTimes(2);
    for (const [args] of send.mock.calls) {
      expect(args.pastedTexts?.[mention].inserted).toBe(" " + mention);
    }
    const restored = get().composerAttachments[KEY].pastedTexts![mention];
    expect(restorePastedText(get().drafts[KEY], mention, restored)).toBe("abc" + original + " again");
  });

  it("retries with retained paste originals even after the composer drops them", async () => {
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" };
    const mention = "@/home/pasted-texts/paste-00000000-0000-0000-0000-000000000001.txt";
    const pastedTexts = { [mention]: { inserted: mention + " ", original: "中😀".repeat(4001) } };
    useChatStore.setState({ active: tab, openTabs: [tab] });
    await useChatStore.getState().send(mention + " ", [], { pastedTexts });
    useChatStore.setState((s) => ({
      streamingByKey: {}, composerAttachments: {},
      bySession: { ...s.bySession, [KEY]: { ...s.bySession[KEY], streaming: false } },
    }));
    await useChatStore.getState().resendLastUser(KEY);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ pastedTexts }));
  });

  it.each([
    { command: false, queued: false, position: "start" },
    { command: true, queued: false, position: "middle" },
    { command: true, queued: true, position: "end" },
  ])("restores only composer input after a refused grant retry ($position, queued=$queued)", async ({ command, queued, position }) => {
    const get = useChatStore.getState;
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" };
    const mention = '@"C:/文字 目录/pasted-texts/paste-00000000-0000-0000-0000-000000000003.txt"';
    const pastedTexts = { [mention]: { inserted: mention + " ", original: "剪贴板😀".repeat(4001) } };
    const body = position === "start" ? mention + " 看图😀" :
      position === "middle" ? "inspect " + mention + " 看图😀" : "inspect 看图😀 " + mention;
    const draft = (command ? "  /ccgui-cua  " : "") + body + "  ";
    const images = ["旧图.png"];
    const pin = (name: string) => {
      selectSelectedBot(tab.workspacePath, tab.sessionId, { id: name, name, avatar: { type: "emoji", value: "🤖" } });
      freezeSelectedBotBlock(tab.workspacePath, tab.sessionId, buildBotBlock({ name, body: name + " private instructions" }));
    };
    pin("first");
    useChatStore.setState({
      active: tab, openTabs: [tab], engines: [engine(tab.engine, true)], sessions: [],
      drafts: { [KEY]: draft }, bySession: { [KEY]: EMPTY_SESSION },
      composerAttachments: { [KEY]: { images, pastedTexts, previews: {}, error: null } },
    });
    const root = createRoot(document.createElement("div"));
    let submit!: (value: string) => void;
    function Composer({ streaming }: { streaming: boolean }) {
      submit = useComposerActions({
        active: tab, sessionKey: KEY, streaming, images: get().composerAttachments[KEY]?.images ?? [],
        clearImages: () => get().setComposerAttachments(KEY, null),
        importImageFiles: vi.fn(), supportsImages: true, composerInputRef: { current: null },
      }).submit;
      return null;
    }
    const send = vi.mocked(ipc.sendMessage);
    send.mockImplementationOnce(async ({ runId, prompt }) => {
      handleEngineEvents([
        { ...denialEvent("/data/x"), runId: runId! },
        { ...tab, runId: runId!, kind: "done", seq: 2, data: {} },
      ], deps());
      return { runId: runId!, sessionId: tab.sessionId, forkText: prompt.replace(mention, "expanded") };
    });
    try {
      act(() => root.render(<Composer streaming={queued} />));
      await act(async () => submit(draft));
      if (queued) {
        const item = get().bySession[KEY].queue[0];
        expect(item).toMatchObject({ draftText: draft, text: body, images, computerUse: true, pastedTexts });
        act(() => useChatStore.setState({ engines: [engine(tab.engine, false)] }));
        expect(await get().sendQueuedNow(item.id, KEY)).toBe(false);
        expect(get().bySession[KEY].queue).toEqual([item]);
        expect(send).not.toHaveBeenCalled();
        act(() => useChatStore.setState({ engines: [engine(tab.engine, true)] }));
        expect(await get().sendQueuedNow(item.id, KEY)).toBe(true);
      }
      expect(send).toHaveBeenCalledOnce();
      expect(send.mock.calls[0][0]).toMatchObject({ computerUse: command, pastedTexts, imagePaths: images });
      expect(send.mock.calls[0][0].prompt).toContain("first private instructions");
      await get().respondToGrant(KEY, grantRows()[0].seq, true);
      expect(grantRows()[0].grant?.status).toBe("granted");
      if (command) {
        act(() => useChatStore.setState({ engines: [engine(tab.engine, false)] }));
        expect(await get().resendLastUser(KEY)).toBe(false);
        expect(send).toHaveBeenCalledOnce();
        act(() => useChatStore.setState({ engines: [engine(tab.engine, true)] }));
      }
      send.mockImplementationOnce(async () => {
        get().setDraft(KEY, "新编辑");
        get().setComposerAttachments(KEY, { images: ["新图.png"], previews: {}, error: null });
        throw Error("launch refused");
      });
      expect(await get().resendLastUser(KEY)).toBe(false);
      expect(get().drafts[KEY]).toBe(draft + "\n新编辑");
      expect(get().composerAttachments[KEY]).toMatchObject({ images: [...images, "新图.png"], pastedTexts });
      pin("current");
      const edited = get().drafts[KEY] + " 修改";
      act(() => root.render(<Composer streaming={false} />));
      await act(async () => submit(edited));
      expect(send).toHaveBeenCalledTimes(3);
      for (const [args] of send.mock.calls) {
        expect(args).not.toHaveProperty("draftText");
        expect(args).toMatchObject({ computerUse: command, pastedTexts });
        expect(args.prompt).not.toContain("/ccgui-cua");
        expect(args.prompt.match(/private instructions/g)).toHaveLength(1);
      }
      const last = send.mock.calls[2][0];
      expect(last.prompt).toContain("current private instructions");
      expect(last.prompt).toContain(body + "  \n新编辑 修改");
      expect(last.imagePaths).toEqual([...images, "新图.png"]);
      const history = localStorage.getItem("ccgui-next.promptHistory")!;
      expect(JSON.parse(history)).toContain(edited.trim());
      for (const value of [history, localStorage.getItem("ccgui-next.promptHistoryCounts")!]) {
        expect(value).not.toContain("private instructions");
        expect(value).not.toContain("剪贴板");
      }
    } finally {
      act(() => root.unmount());
      clearSelectedBot(tab.workspacePath, tab.sessionId);
    }
  });

  it("restores the exact first computer-use command and rechecks capability before a second submit", async () => {
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" };
    const mention = "@/home/pasted-texts/paste-00000000-0000-0000-0000-000000000005.txt";
    const pastedTexts = { [mention]: { inserted: mention + " ", original: "长文本".repeat(4001) } };
    const draft = "  /ccgui-cua  inspect\n" + mention + "  ";
    const get = useChatStore.getState;
    useChatStore.setState({
      active: tab, openTabs: [tab], engines: [engine(tab.engine, true)],
      drafts: { [KEY]: draft }, bySession: { [KEY]: EMPTY_SESSION },
      composerAttachments: { [KEY]: { images: [], pastedTexts, previews: {}, error: null } },
    });
    const root = createRoot(document.createElement("div"));
    let submit!: (value: string) => void;
    function Composer() {
      submit = useComposerActions({
        active: tab, sessionKey: KEY, streaming: false, images: [], clearImages: vi.fn(),
        importImageFiles: vi.fn(), supportsImages: true, composerInputRef: { current: null },
      }).submit;
      return null;
    }
    try {
      act(() => root.render(<Composer />));
      vi.mocked(ipc.sendMessage).mockRejectedValueOnce(Error("spawn refused"));
      await act(async () => submit(draft));
      expect(get().drafts[KEY]).toBe(draft);
      expect(get().composerAttachments[KEY].pastedTexts).toEqual(pastedTexts);
      useChatStore.setState({ engines: [engine(tab.engine, false)] });
      await act(async () => submit(get().drafts[KEY]));
      expect(get().drafts[KEY]).toBe(draft);
      expect(get().bySession[KEY].error).toBe(i18n.t("chat.cuaUnsupportedEngine"));
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        prompt: "inspect\n" + mention, computerUse: true, pastedTexts,
      }));
    } finally {
      act(() => root.unmount());
    }
  });

  it.each(["reloaded", "over budget"])("requires reattachment when paste recovery is %s", async (kind) => {
    await i18n.changeLanguage("en");
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" };
    const mention = '@"C:/My Home/pasted-texts/paste-00000000-0000-0000-0000-000000000002.txt"';
    useChatStore.setState({ active: tab, openTabs: [tab] });
    if (kind === "over budget") {
      await useChatStore.getState().send(mention, [], { pastedTexts: {
        [mention]: { inserted: mention, original: "x".repeat(2 * 1024 * 1024 + 1) },
      } });
    } else {
      // A reload can lose the bytes while the issued identity survives.
      recordPrompt(mention, { [mention]: { inserted: mention, original: "original" } });
      deletePrompt(mention);
      expect(getPromptPasteRecovery(mention)).toBeUndefined();
      useChatStore.setState((s) => ({ bySession: { ...s.bySession, [KEY]: {
        ...EMPTY_SESSION, messages: [{ seq: 1, role: "user", text: mention, ts: null }],
      } } }));
    }
    useChatStore.setState({ streamingByKey: {} });
    vi.mocked(ipc.sendMessage).mockClear();
    await useChatStore.getState().resendLastUser(KEY);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[KEY].error).toContain("Reattach");
  });

  it("retries an ordinary path that has never been issued as a paste", async () => {
    const text = '@"C:/My Home/pasted-texts/paste-00000000-0000-0000-0000-000000000009.txt"';
    useChatStore.setState({
      active: { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" },
      bySession: { [KEY]: { ...EMPTY_SESSION, messages: [{ seq: 1, role: "user", text, ts: null }] } },
    });
    expect(await useChatStore.getState().resendLastUser(KEY)).toBe(true);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ prompt: text }));
  });
});

describe("GrantCard", () => {
  const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
  actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    void i18n.changeLanguage("zh");
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  function render(message: Parameters<typeof GrantCard>[0]["message"]) {
    act(() => root.render(<GrantCard message={message} />));
  }

  it("pending card shows the denied path and both actions", async () => {
    render({
      seq: 9,
      role: "grant",
      text: "Claude requested permissions to read from /data/x, but you haven't granted it yet.",
      path: "/data/x",
      ts: null,
      grant: { status: "pending", dir: "/data" },
    });
    expect(container.textContent).toContain("/data/x");
    expect(container.textContent).toContain("/data");
    expect(container.textContent).toContain(i18n.t("chat.grantAllow"));
    expect(container.textContent).toContain(i18n.t("chat.grantDecline"));
  });

  it("granted card swaps actions for the resend affordance", () => {
    render({
      seq: 9,
      role: "grant",
      text: "",
      path: "/data/x",
      ts: null,
      grant: { status: "granted", dir: "/data" },
    });
    expect(container.textContent).toContain(i18n.t("chat.grantResend"));
    expect(container.textContent).not.toContain(i18n.t("chat.grantAllow"));
  });

  it("pathless denial explains instead of offering a dead allow button", () => {
    render({
      seq: 9,
      role: "grant",
      text: "Claude requested permissions to use Bash, but you haven't granted it yet.",
      path: null,
      ts: null,
      grant: { status: "pending" },
    });
    expect(container.textContent).toContain(i18n.t("chat.grantTitleAction"));
    expect(container.textContent).toContain(i18n.t("chat.grantUnavailable"));
    expect(container.textContent).toContain(i18n.t("chat.grantDismiss"));
    expect(container.textContent).not.toContain(i18n.t("chat.grantAllow"));
    expect(container.textContent).not.toContain(i18n.t("chat.grantDecline"));
  });
});

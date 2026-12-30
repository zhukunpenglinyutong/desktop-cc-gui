import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, expect, it, vi } from "vitest";
import { pickFiles } from "@/lib/platform";
import { useChatStore } from "../store";
import { EMPTY_SESSION } from "../store/stream";
import { moveComposerState, NO_ATTACHMENT_MOVES } from "../store/attachments";
import { useComposerActions } from "./use-composer-actions";

vi.mock("@/lib/platform", async (original) => ({
  ...(await original<typeof import("@/lib/platform")>()),
  pickFiles: vi.fn(),
}));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
const input = { insertText: vi.fn(), focus: vi.fn(), openSlashPicker: vi.fn() };
const composerInputRef = { current: input };
const keyA = "new:claude:/w";
const keyB = "claude/B";
let latest: ReturnType<typeof useComposerActions>;

function Harness({ sessionKey }: { sessionKey: string }) {
  latest = useComposerActions({
    active: { engine: "claude", sessionId: sessionKey === keyA ? null : "B", workspacePath: "/w" },
    sessionKey, streaming: false, images: [], clearImages: vi.fn(), importImageFiles: vi.fn(),
    supportsImages: true, composerInputRef,
  });
  return null;
}

beforeEach(() => {
  vi.clearAllMocks();
  useChatStore.setState({
    drafts: { [keyA]: "草稿 A", [keyB]: "草稿 B" }, archivedSessionKeys: {},
    composerAttachments: {}, composerAttachmentMoves: NO_ATTACHMENT_MOVES,
  });
});

it.each(["switch", "adopt", "archive"])("routes delayed file mentions to the original conversation on %s", async scenario => {
  const picked = Promise.withResolvers<string[]>();
  vi.mocked(pickFiles).mockReturnValueOnce(picked.promise);
  const root = createRoot(document.createElement("div"));
  try {
    await act(async () => root.render(<Harness sessionKey={keyA} />));
    latest.handleAddAttachments();
    await act(async () => {
      if (scenario === "adopt") {
        useChatStore.setState((s) => ({
          drafts: { ...s.drafts, [keyA]: "新对话", "claude/A": "已转正" },
          ...moveComposerState(s, keyA, "claude/A"),
        }));
      } else if (scenario === "archive") {
        useChatStore.setState({ archivedSessionKeys: { [keyA]: true }, drafts: { [keyB]: "草稿 B" } });
      }
      root.render(<Harness sessionKey={keyB} />);
    });
    useChatStore.getState().setDraft(keyB, "B 正在输入🙂");
    await act(async () => picked.resolve(["/w/文件 🙂.md"]));
    expect(input.insertText).not.toHaveBeenCalled();
    expect(input.focus).not.toHaveBeenCalled();
    const drafts = useChatStore.getState().drafts;
    expect(drafts[keyB]).toBe("B 正在输入🙂");
    if (scenario === "archive") expect(drafts[keyA]).toBeUndefined();
    if (scenario === "switch") expect(drafts[keyA]).toBe('草稿 A @"/w/文件 🙂.md" ');
    if (scenario === "adopt") {
      expect(drafts[keyA]).toBe("新对话");
      expect(drafts["claude/A"]).toBe('已转正 @"/w/文件 🙂.md" ');
    }
    latest.handleDroppedPaths(["/w/b.md"]);
    expect(input.insertText).toHaveBeenCalledWith("@/w/b.md ");
  } finally {
    await act(async () => root.unmount());
  }
});

it.each([false, true])("keeps unsent composer input if a catalog update replaces its source (streaming=%s)", async streaming => {
  const root = createRoot(document.createElement("div"));
  const before = useChatStore.getState();
  const active = { engine: "claude", sessionId: "B", workspacePath: "/w" };
  const source = {
    ...active, title: "B", remote: true, remotePath: "/before", filePath: "",
    fileSize: 1, fileMtimeMs: 1, preview: "", createdAt: 1, updatedAt: 1, messageCount: 1,
    pinned: false, customTitle: null,
  };
  const send = vi.fn(async () => false);
  const queueMessage = vi.fn();
  const clearImages = vi.fn();
  function Composer() {
    latest = useComposerActions({
      active, sessionKey: keyB, streaming, images: ["photo.png"], clearImages,
      importImageFiles: vi.fn(), supportsImages: true, composerInputRef,
    });
    return null;
  }
  try {
    useChatStore.setState({
      active, openTabs: [active], sessions: [source], send, queueMessage, actionError: null,
      bySession: { [keyB]: { ...EMPTY_SESSION, historySource: source } },
    });
    await act(async () => root.render(<Composer />));
    act(() => {
      useChatStore.setState({ sessions: [{ ...source, remotePath: "/after" }] });
      latest.submit("草稿 B");
    });
    const state = useChatStore.getState();
    expect(state.actionError).toBeTruthy();
    expect(state.drafts[keyB]).toBe("草稿 B");
    expect(clearImages).not.toHaveBeenCalled();
    expect(send).not.toHaveBeenCalled();
    expect(queueMessage).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
    useChatStore.setState(before);
  }
});

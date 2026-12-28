import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, expect, it, vi } from "vitest";
import { pickFiles } from "@/lib/platform";
import { useChatStore } from "../store";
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

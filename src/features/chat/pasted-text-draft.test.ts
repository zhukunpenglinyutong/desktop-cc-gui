import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { NO_ATTACHMENT_MOVES, moveComposerState } from "./store/attachments";
import { restorePastedText, savePastedTextForDraft } from "./pasted-text-draft";
import { getPromptHistory, getPromptPasteRecovery, recordPrompt } from "./prompt-history";

const key = "claude/paste-draft";
const pending = '@"/.ccgui-paste-pending/1-2-3-4"';
const mention = "@/home/user/pasted-texts/paste-issued.txt";
const original = "  长文本😀\r\n尾部  ";

beforeEach(() => {
  const active = { engine: "claude", sessionId: "paste-draft", workspacePath: "/workspace" };
  useChatStore.setState({
    drafts: {}, composerAttachments: {}, composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    active, openTabs: [active], permission: "bypass",
    engines: [{ id: "claude", enabled: true, available: true, supportsImages: true,
      permissions: ["bypass"], pastedTextFilePermissions: ["bypass"] }],
    workspaces: [{ id: "ws", name: "ws", path: active.workspacePath, lastOpenedAt: null, sortOrder: null, groupId: null }],
  });
  vi.spyOn(ipc, "savePastedText").mockResolvedValue("/home/user/pasted-texts/paste-issued.txt");
});
afterEach(() => { vi.restoreAllMocks(); });

describe("pasted text draft recovery", () => {
  it("restores each generated separator independently", async () => {
    const cases = [
      ["abc", "tail", " @/home/user/pasted-texts/paste-issued.txt ", "left"] as const,
      ["abc", " tail", " @/home/user/pasted-texts/paste-issued.txt", "left"] as const,
      ["abc ", "tail", "@/home/user/pasted-texts/paste-issued.txt ", "right"] as const,
      ["abc ", " tail", "@/home/user/pasted-texts/paste-issued.txt", "none"] as const,
    ];
    for (const [before, after, inserted, removed] of cases) {
      useChatStore.setState({
        drafts: { [key]: before + pending + after },
        composerAttachments: {},
        composerAttachmentMoves: NO_ATTACHMENT_MOVES,
      });
      await savePastedTextForDraft(key, pending, original, (apply) => apply());
      const draft = useChatStore.getState().drafts[key];
      expect(draft).toBe(before + inserted + after);
      const edited = removed === "left"
        ? draft.replace(inserted, inserted.slice(1))
        : removed === "right"
          ? draft.replace(inserted, inserted.slice(0, -1))
          : draft;
      expect(restorePastedText(edited, mention, { inserted, original })).toBe(before + original.replace(/\r\n/g, "\n") + after);
    }
  });

  it("keeps user spaces added after history trimmed a generated separator", async () => {
    useChatStore.getState().setDraft(key, "abc" + pending);
    await savePastedTextForDraft(key, pending, original, (apply) => apply());
    const { drafts, composerAttachments } = useChatStore.getState();
    recordPrompt(drafts[key], composerAttachments[key].pastedTexts);
    const entry = getPromptHistory().at(-1)!;
    const paste = getPromptPasteRecovery(entry)![mention];
    expect(paste).toEqual({ inserted: " " + mention + " ", original });
    expect(restorePastedText(entry + " again", mention, paste)).toBe("abc" + original.replace("\r\n", "\n") + " again");
    expect(restorePastedText(entry, mention, paste)).toBe("abc" + original.replace("\r\n", "\n"));
  });

  it("never follows a copied marker after deletion, even if it reappears in the original tab", async () => {
    const writing = Promise.withResolvers<string>();
    vi.mocked(ipc.savePastedText).mockReturnValueOnce(writing.promise);
    const { setDraft } = useChatStore.getState();
    setDraft(key, pending);
    const saving = savePastedTextForDraft(key, pending, original, (apply) => apply());
    setDraft("claude/other", pending);
    setDraft(key, "");
    setDraft(key, "new " + pending);
    const before = useChatStore.getState();
    await actResolve(writing, saving);
    expect(useChatStore.getState().drafts).toBe(before.drafts);
    expect(useChatStore.getState().composerAttachments).toBe(before.composerAttachments);
  });

  it("follows adoption past log expiry with a copied marker elsewhere and applies only once", async () => {
    const writing = Promise.withResolvers<string>();
    vi.mocked(ipc.savePastedText).mockReturnValueOnce(writing.promise);
    useChatStore.getState().setDraft(key, pending);
    let finish!: () => void;
    const saving = savePastedTextForDraft(key, pending, original, (apply) => { finish = apply; });
    const adopted = "claude/native";
    useChatStore.setState((state) => ({
      ...moveComposerState(state, key, adopted),
      drafts: { [adopted]: pending, [key]: "other " + pending },
    }));
    await actResolve(writing, saving);
    useChatStore.setState((state) => {
      let moved = moveComposerState(state, "from", "to");
      for (let i = 0; i < 33; i++) {
        moved = moveComposerState(moved, "from" + i, "to" + i);
      }
      return moved;
    });
    finish();
    expect(useChatStore.getState().drafts).toEqual({ [adopted]: mention + " ", [key]: "other " + pending });
    useChatStore.getState().setDraft(adopted, pending);
    finish();
    expect(useChatStore.getState().drafts[adopted]).toBe(pending);
  });

  it("finds the unique live placeholder after unrelated moves expire the log", async () => {
    const writing = Promise.withResolvers<string>();
    vi.mocked(ipc.savePastedText).mockReturnValueOnce(writing.promise);
    useChatStore.setState({ drafts: { [key]: pending }, composerAttachmentMoves: NO_ATTACHMENT_MOVES });
    const saving = savePastedTextForDraft(key, pending, original, (apply) => apply());
    for (let i = 0; i < 33; i++) {
      const from = `claude/unrelated-${i}`;
      const to = `claude/unrelated-next-${i}`;
      useChatStore.setState((state) => moveComposerState(state, from, to));
    }
    await actResolve(writing, saving);
    expect(useChatStore.getState().drafts[key]).toContain(mention);
  });

  it("recovers only in the verified owner when its marker is ambiguous", async () => {
    const writing = Promise.withResolvers<string>();
    vi.mocked(ipc.savePastedText).mockReturnValueOnce(writing.promise);
    useChatStore.getState().setDraft(key, pending);
    const saving = savePastedTextForDraft(key, pending, original, apply => apply());
    useChatStore.getState().setDraft(key, pending + "!" + pending);
    useChatStore.getState().setDraft("claude/other", pending);
    await actResolve(writing, saving);
    expect(useChatStore.getState().drafts).toEqual({
      [key]: original.replace("\r\n", "\n") + "!", "claude/other": pending,
    });
    expect(useChatStore.getState().composerAttachments).toEqual({});
    expect(useChatStore.getState().composerAttachmentMoves.pendingPastes).toBeUndefined();
  });
});

async function actResolve(
  writing: PromiseWithResolvers<string>,
  saving: Promise<void>,
): Promise<void> {
  writing.resolve("/home/user/pasted-texts/paste-issued.txt");
  await saving;
}

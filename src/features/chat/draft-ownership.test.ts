import { engineDeps, resetStore } from "./chat-store-test-fixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { sha256Hex } from "@/lib/sha256";
import {
  clearSelectedBot, forgetBotSelection, freezeSelectedBotBlock, getSelectedBot, migrateSelectedBot, refreshBotBlocks,
  refreshSelectedBotBlock, restoreSelectedBot, selectSelectedBot, selectionLeaseCountForTests,
  watchSelectedBot,
} from "@/features/bots/selected-bot";
import { useChatStore } from "./store";
import { dropComposerState, NO_ATTACHMENT_MOVES } from "./store/attachments";
import { handleEngineEvents } from "./store/engine-events";
import {
  invalidateDraft, invalidateTab, ownershipCountsForTests, watchDraft, watchTab,
  type OwnershipLease,
} from "./store/ownership";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";

const root = "/ws/ownership";
const source = { engine: "claude", sessionId: null, workspacePath: root };
const target = { ...source, engine: "codex" };
const key = sessionKey(source.engine, null, root);
const other = sessionKey(target.engine, null, root);
const pick = { id: "owner", name: "Owner", avatar: { type: "emoji" as const, value: "🧭" } };
const store = useChatStore.getState;
const leases: OwnershipLease[] = [];
function track(lease: OwnershipLease) {
  leases.push(lease);
  return lease;
}

beforeEach(() => {
  resetStore();
  useChatStore.setState({
    openTabs: [source, target], active: source, activeEngine: source.engine,
    bySession: {}, drafts: { [key]: "initial" }, composerAttachments: {},
    composerAttachmentMoves: NO_ATTACHMENT_MOVES, parkedPendingChats: {},
    pendingRuntimeSwitch: null,
  });
});

afterEach(() => {
  for (const lease of leases.splice(0)) lease.release();
  expect(ownershipCountsForTests()).toEqual({ tabs: 0, drafts: 0 });
  expect(selectionLeaseCountForTests()).toBe(0);
  clearSelectedBot(root, null, source.engine);
  clearSelectedBot(root, null, target.engine);
  clearSelectedBot(root, "native");
});

describe("ordinary draft parked during an OMP summary edit", () => {
  const engine = "omp";
  const tab = { engine, sessionId: "edit-source", workspacePath: root };
  const pending = sessionKey(engine, null, root);
  const original = "普通草稿 🧭";
  const block = "frozen ordinary instructions";

  afterEach(() => {
    clearSelectedBot(root, null, engine);
    clearSelectedBot(root, "ordinary-native", engine);
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReset();
  });

  it.each(["deleted", "refreshed", "unchanged"])("sends the restored draft when its assistant is %s", async (change) => {
    const text = "edit the second question";
    useChatStore.setState({
      activeEngine: engine, active: tab, openTabs: [tab, { ...tab, sessionId: null }],
      sessions: [], drafts: { [pending]: original },
      bySession: {
        [sessionKey(engine, tab.sessionId, root)]: { ...EMPTY_SESSION, messages: [
          { role: "user", seq: 1, text: "first question", ts: null },
          { role: "assistant", seq: 2, text: "first answer", ts: null },
          { role: "user", seq: 3, text, ts: null },
        ] },
      },
    });
    const attachments = { images: ["ordinary.png"], previews: {}, error: null };
    store().setComposerAttachments(pending, attachments);
    selectSelectedBot(root, null, { ...pick, source: "builtIn" }, engine);
    freezeSelectedBotBlock(root, null, block, engine);
    vi.mocked(ipc.previewTurnFiles).mockResolvedValue({
      available: true, files: [], conflicts: [], incomplete: false, otherRunning: false,
    });
    await store().requestRevert({
      ...tab, mode: "edit", text, images: ["edit.png"], forkAnchor: null,
      turnAnchor: { seqHint: 3, userTextSha256: sha256Hex(text), tailOccurrence: 0 },
    });
    expect(await store().confirmPendingRevert()).toBe(pending);
    expect(store().bySession[pending].continuation).toContain("first answer");
    expect(store().parkedPendingChats[pending]?.draft).toBe(original);
    expect(getSelectedBot(root, null, engine)).toBeNull();

    if (change === "deleted") forgetBotSelection(pick.id);
    if (change === "refreshed") refreshBotBlocks(pick.id);
    store().closeTab(engine, null, root);
    store().startNewChat(root, engine);
    const restored = store();
    expect(restored.drafts[pending]).toBe(original);
    expect(restored.composerAttachments[pending]).toEqual(attachments);
    expect(restored.parkedPendingChats[pending]).toBeUndefined();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockResolvedValue({
      id: pick.id, name: pick.name, icon: null, prompt: "current instructions", promptHash: "test-placeholder",
    });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({
      runId: runId!, sessionId: "ordinary-native",
    }));
    expect(await restored.send(restored.drafts[pending], restored.composerAttachments[pending].images)).toBe(true);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    const sent = vi.mocked(ipc.sendMessage).mock.calls[0][0];
    handleEngineEvents([{
      engine, runId: sent.runId!, sessionId: "ordinary-native", seq: 1, kind: "done", data: { usage: null },
    }], engineDeps());
    expect(sent.imagePaths).toEqual(attachments.images);
    expect(sent.promptContributions).toEqual([]);
    expect(sent.prompt).toContain(original);
    if (change === "unchanged") expect(sent.prompt).toContain(block);
    else expect(sent.prompt).not.toContain(block);
    if (change === "refreshed") {
      expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledWith(pick.id);
      expect(sent.prompt).toContain("current instructions");
    } else {
      expect(ipc.resolveEnabledBuiltInAgent).not.toHaveBeenCalled();
    }
    const selected = getSelectedBot(root, "ordinary-native", engine);
    if (change === "deleted") {
      expect(sent.prompt).toBe(original);
      expect(selected).toBeNull();
    } else {
      expect(selected?.id).toBe(pick.id);
    }
  });
});

describe("ownership lifetimes", () => {
  it.each([
    ["tab", watchTab, invalidateTab],
    ["draft", watchDraft, invalidateDraft],
  ] as const)("isolates concurrent and replacement %s leases", (_, watch, invalidate) => {
    const first = track(watch(key));
    const second = track(watch(key));
    first.release();
    first.release();
    expect(first.isCurrent()).toBe(false);
    expect(second.isCurrent()).toBe(true);
    invalidate(key);
    const next = track(watch(key));
    second.release();
    expect(second.isCurrent()).toBe(false);
    expect(next.isCurrent()).toBe(true);
  });

  it("retains no entries for edits, invalidations or selections without watchers", () => {
    for (let i = 0; i < 128; i++) {
      const id = String(i);
      invalidateTab(id);
      invalidateDraft(id);
      selectSelectedBot(root, id, pick);
      clearSelectedBot(root, id);
    }
    expect(ownershipCountsForTests()).toEqual({ tabs: 0, drafts: 0 });
    expect(selectionLeaseCountForTests()).toBe(0);
  });

  it("preserves focus and metadata changes but rejects a reopened tab with identical text", () => {
    const tab = track(watchTab(key));
    const draft = track(watchDraft(key));
    store().focusTab(target.engine, null, root);
    store().moveTab(source.engine, null, root, 1);
    useChatStore.setState((s) => ({
      openTabs: s.openTabs.map((t) => ({ ...t, model: "another" })),
      bySession: { [key]: { ...EMPTY_SESSION, error: "status" } },
    }));
    expect(tab.isCurrent() && draft.isCurrent()).toBe(true);
    store().closeTab(source.engine, null, root);
    store().startNewChat(root, source.engine);
    expect(store().drafts[key]).toBe("initial");
    expect(tab.isCurrent() || draft.isCurrent()).toBe(false);
  });

  it("detects text, attachment and rewind edits even when the original values return", () => {
    const tab = track(watchTab(key));
    const text = track(watchDraft(key));
    store().setDraft(key, "edited");
    store().setDraft(key, "initial");
    expect(text.isCurrent()).toBe(false);
    const images = track(watchDraft(key));
    store().setComposerAttachments(key, { images: ["photo"], previews: {}, error: null });
    store().setComposerAttachments(key, null);
    expect(images.isCurrent()).toBe(false);
    const rewind = track(watchDraft(key));
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, continuation: "summary" } } });
    useChatStore.setState({ bySession: {} });
    expect(rewind.isCurrent()).toBe(false);
    expect(tab.isCurrent()).toBe(true);
  });

  it("retires a displaced composer even when its key and text are reused", () => {
    const tab = track(watchTab(key));
    const draft = track(watchDraft(key));
    const sibling = track(watchTab(other));
    useChatStore.setState((s) => dropComposerState(s, [key]));
    expect(tab.isCurrent() || draft.isCurrent()).toBe(false);
    expect(sibling.isCurrent()).toBe(true);
  });

  it("invalidates both owners on retarget and preserves both on a focus-only switch", () => {
    store().setDraft(other, "independent");
    const old = track(watchTab(key));
    const destination = track(watchTab(other));
    store().setActiveEngine(target.engine);
    expect(old.isCurrent() && destination.isCurrent()).toBe(true);
    store().focusTab(source.engine, null, root);
    store().setDraft(other, "");
    const draft = track(watchDraft(other));
    store().setActiveEngine(target.engine);
    expect(old.isCurrent() || destination.isCurrent() || draft.isCurrent()).toBe(false);
  });

  it("preserves prompt updates and invalidates re-selection, restore, migration and deletion", () => {
    const watch = () => track(watchSelectedBot(root, null, source.engine));
    const empty = watch();
    selectSelectedBot(root, null, pick, source.engine);
    expect(empty.isCurrent()).toBe(false);
    const selected = watch();
    freezeSelectedBotBlock(root, null, "frozen", source.engine);
    refreshSelectedBotBlock(root, null, source.engine);
    selectSelectedBot(root, null, pick, target.engine);
    expect(selected.isCurrent()).toBe(true);
    selectSelectedBot(root, null, pick, source.engine);
    expect(selected.isCurrent()).toBe(false);
    const replacement = watch();
    restoreSelectedBot(root, null, pick, source.engine);
    expect(replacement.isCurrent()).toBe(false);
    const pending = watch();
    const destination = track(watchSelectedBot(root, "native"));
    migrateSelectedBot(root, "native", source.engine);
    expect(pending.isCurrent() || destination.isCurrent()).toBe(false);
    const migrated = track(watchSelectedBot(root, "native"));
    forgetBotSelection(pick.id);
    expect(migrated.isCurrent()).toBe(false);
    const cleared = watch();
    clearSelectedBot(root, null, source.engine);
    expect(cleared.isCurrent()).toBe(false);
  });
});

import { conversationIpc } from "../chat-ipc-test-fixture";
import { deps, resetTurn } from "../chat-turn-test-fixture";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { useChatStore } from "../store";
import { handleEngineEvents } from "../store/engine-events";
import { sessionKey } from "../store/persistence";
import { EMPTY_SESSION } from "../store/stream";
import { setAutoCompactEnabled, setAutoCompactThreshold } from "../auto-compact-context";
import { ConversationFooter } from "./ConversationFooter";

vi.mock("@/lib/ipc", () => ({ ipc: {
  ...conversationIpc(),
  rememberSessionProvider: vi.fn(async () => {}),
  isSessionEffortPending: vi.fn(() => false),
} }));
vi.mock("@/components/application/ai-chat/ai-chat-composer", () => ({
  Composer: () => null,
  StatusBar: () => null,
}));
vi.mock("@/components/application/ai-chat/message-queue", () => ({ MessageQueue: () => null }));
vi.mock("@/features/plugins/boundary/composer-slot-extras", () => ({ ComposerSlotExtras: () => null }));
vi.mock("./RunStatusStrip", () => ({ RunStatusStrip: () => null }));
vi.mock("./QuestionDock", () => ({ QuestionDock: () => null, usePendingQuestion: () => null }));
vi.mock("./PlanReviewDock", () => ({ PlanReviewDock: () => null, usePendingPlanReview: () => null }));
vi.mock("./use-composer-file-drop", () => ({
  useComposerFileDrop: () => ({ dropRef: { current: null }, isDragOver: false }),
}));

const noop = () => {};
const props = {
  workspaces: [], queue: [], onRemoveQueued: noop, onMoveQueued: noop, onSendQueuedNow: noop,
  imageError: null, branchError: null, onDismissImageError: noop, onDismissBranchError: noop,
  images: [], previews: {}, onRemoveImage: noop, draft: "", onDraftChange: noop, onSubmit: noop,
  sendShortcut: "enter", onStop: noop, streaming: false, noEnabledEngines: false,
  composerInputRef: { current: null }, addMenu: null, cliMenu: null, permissionMenu: null,
  supportsImages: false, onPasteImages: noop, sessionUsage: { input: 90 }, contextMax: 100,
  branch: undefined, branches: undefined, branchRepoName: undefined, onBranchSelect: noop, startNewChat: noop,
};

it.each(["unchanged", "focus", "closed", "permission", "restored"])("binds threshold compaction and its continuation to the initiating pane (%s)", async change => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  const engine = "codex";
  const sessionId = "shared-" + change;
  const first = { engine, sessionId, workspacePath: "/a", permission: "bypass" as const };
  const origin = { engine, sessionId, workspacePath: "/b", permission: "manual" as const };
  const key = sessionKey(engine, sessionId, origin.workspacePath);
  const root = createRoot(document.createElement("div"));
  const requests = vi.mocked(ipc.sendMessage);
  const done = (runId: string) => handleEngineEvents([
    { engine, sessionId, runId, seq: 1, kind: "done", data: { usage: null } },
  ], deps());
  try {
    resetTurn({
      active: origin, activeEngine: engine, openTabs: [first, origin], sessions: [],
      bySession: { [key]: { ...EMPTY_SESSION } }, providers: {}, models: {}, efforts: {},
    });
    requests.mockImplementation(async args => ({ runId: args.runId!, sessionId }));
    setAutoCompactEnabled(key, true);
    setAutoCompactThreshold(key, 50);
    await act(async () => root.render(<ConversationFooter {...props} active={origin} />));
    expect(requests).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      prompt: "/compact", permission: "manual", workspacePath: "/b", sessionId,
    }));
    await act(async () => {
      const state = useChatStore.getState();
      if (change === "closed") state.closeTab(engine, sessionId, origin.workspacePath);
      if (change === "permission" || change === "restored") state.setPermission("bypass");
      if (change === "restored") state.setPermission("manual");
      if (change === "focus") state.focusTab(engine, sessionId, first.workspacePath);
      done(requests.mock.calls[0][0].runId!);
      await vi.advanceTimersByTimeAsync(500);
    });
    if (change === "closed" || change === "permission" || change === "restored") {
      expect(requests).toHaveBeenCalledTimes(1);
    } else {
      expect(requests).toHaveBeenCalledTimes(2);
      expect(requests).toHaveBeenLastCalledWith(expect.objectContaining({
        prompt: i18n.t("chat.autoCompactResume"), workspacePath: "/b", sessionId, permission: "manual",
      }));
      await act(async () => done(requests.mock.calls[1][0].runId!));
    }
  } finally {
    await act(async () => root.unmount());
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});

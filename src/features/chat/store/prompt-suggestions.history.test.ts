import { WS, engineDeps, resetStore } from "../chat-store-test-fixture";
import { beforeEach, afterEach, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { WEB_BRIDGE_RECONNECTED_EVENT } from "@/lib/settings-events";
import { useChatStore } from "../store";
import { handleEngineEvents } from "./engine-events";
import { EMPTY_SESSION } from "./stream";
import {
  beginPromptSuggestionTurn, getPromptSuggestion, observePromptSuggestion,
  resetPromptSuggestions, setPromptSuggestionsEnabled,
} from "../prompt-suggestions";

const { getState: get, setState: set } = useChatStore;
const session = {
  engine: "claude", sessionId: "s", workspacePath: WS, filePath: "", fileSize: 0,
  fileMtimeMs: 0, createdAt: 1, updatedAt: 1, messageCount: 1, title: "", preview: "",
  pinned: false, customTitle: null,
} satisfies SessionMeta;
const key = "claude/s";
const page = {
  messages: [{ role: "assistant" as const, seq: 2, text: "部署完成", ts: null }],
  nextBefore: null, subagentHistory: [],
};

function suggestion(runId: string) {
  const event = { ...session, runId, seq: 1, data: { text: runId } };
  observePromptSuggestion(key, { ...event, kind: "done" });
  observePromptSuggestion(key, { ...event, kind: "prompt_suggestion" });
}
beforeEach(() => {
  resetStore();
  set({ active: session, openTabs: [session], sessions: [session], bySession: { [key]: { ...EMPTY_SESSION } } });
  setPromptSuggestionsEnabled(true);
  beginPromptSuggestionTurn(key, "old");
  suggestion("old");
});
afterEach(resetPromptSuggestions);

it.each(["reload", "select", "archive", "delete"] as const)("%s 清除旧建议并拒收迟到结果", async (action) => {
  if (action === "reload" || action === "select") vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(page);
  if (action === "reload") await get().reloadSession(session);
  if (action === "select") await get().selectSession("claude", "s", WS);
  if (action === "archive") await get().archiveSession(session);
  if (action === "delete") await get().deleteSession("claude", "s");
  if (action === "reload" || action === "select") {
    expect(get().bySession[key].messages.at(-1)?.text).toBe("部署完成");
  }
  expect(getPromptSuggestion(key)).toBeNull();
  suggestion("old");
  expect(getPromptSuggestion(key)).toBeNull();
  beginPromptSuggestionTurn(key, "old");
  suggestion("old");
  expect(getPromptSuggestion(key)).toBeNull();
});

it.each([true, false])("Codex 替换历史后拒收旧预测，刷新前已到达 %s", async (early) => {
  const codex = { ...session, engine: "codex" } satisfies SessionMeta;
  const target = "codex/s";
  set({ active: codex, sessions: [codex], openTabs: [codex], bySession: { [target]: { ...EMPTY_SESSION } } });
  const event = { ...codex, runId: "old-codex", seq: 1, data: { text: "旧建议" } };
  beginPromptSuggestionTurn(target, event.runId);
  observePromptSuggestion(target, { ...event, kind: "done" });
  if (early) observePromptSuggestion(target, { ...event, kind: "prompt_suggestion" });
  expect(getPromptSuggestion(target)).toBe(early ? "旧建议" : null);
  vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(page);
  await get().reloadSession(codex);
  expect(get().bySession[target].messages.at(-1)?.text).toBe("部署完成");
  observePromptSuggestion(target, { ...event, kind: "prompt_suggestion" });
  expect(getPromptSuggestion(target)).toBeNull();
});

it("跨端归档同步后旧预测失效", async () => {
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([session]);
  await get().refreshSessions();
  expect(get().archivedSessionKeys[key]).toBe(true);
  suggestion("old");
  expect(getPromptSuggestion(key)).toBeNull();
});

it("刷新失败保留当前仍有效的建议", async () => {
  vi.mocked(ipc.loadSessionPage).mockRejectedValueOnce(new Error("offline"));
  await get().reloadSession(session);
  expect(getPromptSuggestion(key)).toBe("old");
});

it("刷新期间完成的新回合不被旧快照清除", async () => {
  const waiting = Promise.withResolvers<typeof page>();
  vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(waiting.promise);
  const read = get().reloadSession(session);
  beginPromptSuggestionTurn(key, "new");
  suggestion("new");
  waiting.resolve(page);
  await read;
  expect(getPromptSuggestion(key)).toBe("new");
});

it("Web 重连时即使设置仍然开启也不能复用旧建议", async () => {
  await get().init();
  setPromptSuggestionsEnabled(true);
  beginPromptSuggestionTurn(key, "before-reconnect");
  suggestion("before-reconnect");
  expect(getPromptSuggestion(key)).toBe("before-reconnect");
  window.dispatchEvent(new Event(WEB_BRIDGE_RECONNECTED_EVENT));
  beginPromptSuggestionTurn(key, "before-reconnect", true);
  suggestion("before-reconnect");
  expect(getPromptSuggestion(key)).toBeNull();
  beginPromptSuggestionTurn(key, "new");
  suggestion("new");
  expect(getPromptSuggestion(key)).toBe("new");
});

it.each([
  { early: true, dismissed: true, launch: false }, { early: false, dismissed: true, launch: false },
  { early: true, dismissed: true, launch: true }, { early: false, dismissed: true, launch: true },
  { early: true, dismissed: false, launch: true }, { early: false, dismissed: false, launch: true },
])("旧回合先恢复 $early，重复启动 $launch，新回合忽略 $dismissed", async ({ early, dismissed, launch }) => {
  const deps = engineDeps();
  const a = { ...session, runId: "old" };
  handleEngineEvents([{ ...a, kind: "done", seq: 1, data: { awaitingFollowup: true } }], deps);
  const resume = () => handleEngineEvents([
    { ...a, kind: "turn_resumed", seq: 2, data: null },
    ...(launch ? [{ ...a, kind: "launch" as const, seq: 3, data: { model: "old" } }] : []),
    { ...a, kind: "delta", seq: 4, data: "A" },
    { ...a, kind: "done", seq: 5, data: {} },
  ], deps);
  const started = Promise.withResolvers<string>();
  const receipt = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockImplementationOnce((request) => {
    started.resolve(request.runId!);
    return receipt.promise;
  });
  const sending = get().send("hi", []);
  const b = { ...session, runId: await started.promise };
  if (dismissed) {
    get().setDraft(key, "已输入");
    get().setDraft(key, "");
  }
  if (early) resume();
  receipt.resolve(b);
  await sending;
  if (!early) resume();
  handleEngineEvents([
    { ...b, kind: "launch", seq: 1, data: { model: "test" } },
    { ...b, kind: "delta", seq: 2, data: "B" },
    { ...b, kind: "done", seq: 3, data: {} },
    { ...b, kind: "prompt_suggestion", seq: 4, data: { text: "继续" } },
  ], deps);
  expect(getPromptSuggestion(key)).toBe(dismissed ? null : "继续");
});

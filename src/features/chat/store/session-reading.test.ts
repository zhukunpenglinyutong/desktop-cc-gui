import { WS, resetStore } from "../chat-store-test-fixture";
import { beforeEach, expect, it, vi } from "vitest";
import { ipc, type SessionMeta, type SessionPage } from "@/lib/ipc";
import { useChatStore } from "../store";
import { EMPTY_SESSION } from "./stream";

const tab = { engine: "codex", sessionId: "reopen", workspacePath: WS };
const key = "codex/reopen";
const meta: SessionMeta = {
  ...tab, title: "历史窗口", filePath: "/tmp/history", fileSize: 1, fileMtimeMs: 1,
  preview: "", createdAt: 1, updatedAt: 2, messageCount: 42, pinned: false, customTitle: null,
};

function page(text: string, nextBefore: number | null): SessionPage {
  return {
    messages: [{ seq: 40, role: "assistant", text, ts: null }],
    subagentHistory: [],
    nextBefore,
  };
}

beforeEach(() => {
  resetStore();
  useChatStore.setState({
    sessions: [meta],
    openTabs: [tab],
    active: tab,
    bySession: { [key]: { ...EMPTY_SESSION, ...page("原窗口", 40) } },
  });
});

it.each(["success", "failure"])("ignores late %s from an older page across archive and reopen", async outcome => {
  const earlier = Promise.withResolvers<SessionPage>();
  const fresh = Promise.withResolvers<SessionPage>();
  vi.mocked(ipc.loadSessionPage)
    .mockReturnValueOnce(earlier.promise)
    .mockReturnValueOnce(fresh.promise);
  const state = useChatStore.getState();
  const oldRead = state.loadEarlier(key);
  await state.archiveSession(meta);
  expect(useChatStore.getState().bySession[key]).toBeUndefined();
  vi.mocked(ipc.listSessions).mockResolvedValueOnce([meta]);
  await state.refreshSessions();
  const newRead = state.selectSession(tab.engine, tab.sessionId, WS);
  const newer = useChatStore.getState().bySession[key];
  expect(newer.loading).toBe(true);
  if (outcome === "failure") earlier.reject(new Error("old page failed"));
  else earlier.resolve(page("旧页", null));
  await oldRead;
  expect(useChatStore.getState().bySession[key]).toBe(newer);
  fresh.resolve(page("新消息🙂", 12));
  await newRead;
  expect(useChatStore.getState().bySession[key]).toMatchObject({
    loading: false,
    error: null,
    messages: [{ text: "新消息🙂" }],
    nextBefore: 12,
  });
});

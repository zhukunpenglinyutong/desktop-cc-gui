import { vi } from "vitest";
import type { SessionMeta } from "@/lib/ipc";
import { historyIpc } from "./chat-ipc-test-fixture";
import { resetTurn } from "./chat-turn-test-fixture";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    ...historyIpc(),
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    listPlanReviews: vi.fn(async () => []),
    bindSessionProviderIfAbsent: vi.fn(async () => true),
    rememberSessionProvider: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    listEngines: vi.fn(async () => []),
    getCliConfig: vi.fn(async () => null),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
  },
}));

export const WS = "S:\\AIWorker\\demo";
export const SID = "01a08ac1-a5b3-4a3f-9a4a-1ac1a08ac1a5";

export function modelFixture(engine: string, defaultModel: string) {
  function meta(model?: string, effort?: string): SessionMeta {
    return {
      engine,
      sessionId: SID,
      workspacePath: WS,
      filePath: "s.jsonl",
      fileSize: 1,
      fileMtimeMs: 1,
      title: "继续任务",
      preview: "",
      createdAt: 1,
      updatedAt: 2,
      messageCount: 2,
      pinned: false,
      customTitle: null,
      model: model ?? null,
      effort: effort ?? null,
    };
  }

  const reset = () => resetTurn({ sessions: [], models: { [engine]: defaultModel } });
  return { meta, reset };
}

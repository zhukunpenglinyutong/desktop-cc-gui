import { vi } from "vitest";
import { useChatStore } from "./store";
import { type EngineEventDeps } from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { ASK_OTHER_OPTION } from "./store/ask-loop";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    answerQuestion: vi.fn(async () => {}),
    interruptSession: vi.fn(async () => true),
    rescanSessions: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

export const KEY = sessionKey("claude", "s-1", "/tmp/ws");
export const QUESTION_TEXT = "选哪个方案？";

export function deps(): EngineEventDeps {
  return {
    set: useChatStore.setState,
    get: useChatStore.getState,
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}

export function questionEvent(requestId = "req-1") {
  return {
    runId: "run-1",
    sessionId: "s-1",
    engine: "claude",
    seq: 1,
    kind: "question" as const,
    data: {
      requestId,
      toolUseId: "call_1",
      input: {
        questions: [
          {
            question: QUESTION_TEXT,
            header: "方案",
            options: [
              { label: "A", description: "方案 A" },
              { label: "B", description: "方案 B" },
            ],
          },
        ],
      },
    },
  };
}

export function settledEvent(requestId = "req-1") {
  return {
    runId: "run-1",
    sessionId: "s-1",
    engine: "claude",
    seq: 2,
    kind: "question_settled" as const,
    data: { requestId },
  };
}

export function cardRows() {
  return (useChatStore.getState().bySession[KEY]?.messages ?? []).filter(
    (m) => m.role === "question",
  );
}

export const MULTI_TEXT = "你更关注哪个方向？（可多选）";
export const MULTI_TITLE = `${MULTI_TEXT} (3/3)`;
const MULTI_OPTIONS = [
  { label: "代码重构", description: "重构" },
  { label: "前端体验", description: "体验" },
  { label: "性能优化", description: "性能" },
];

/** The persisted ask tool row: the only place multi-select is declared. */
export const askToolRow = () => ({
  seq: 2,
  role: "tool",
  text: "提问",
  ts: null,
  args: {
    questions: [
      { question: "先做哪一步？", header: "步", options: [{ label: "A" }], multi: false },
      { question: "再做什么？", header: "步", options: [{ label: "B" }], multi: false },
      { question: MULTI_TEXT, header: "方向", options: MULTI_OPTIONS, multi: true },
    ],
  },
});

export const selectFrame = (requestId: string, title: string) => ({
  runId: "run-1",
  sessionId: "s-1",
  engine: "claude",
  seq: 3,
  kind: "question" as const,
  data: {
    requestId,
    toolUseId: "call_ask",
    input: {
      questions: [
        { question: title, header: "提问", options: [...MULTI_OPTIONS, { label: ASK_OTHER_OPTION }] },
      ],
      extui: { method: "select" },
    },
  },
});

export const editorFrame = (requestId: string) => ({
  runId: "run-1",
  sessionId: "s-1",
  engine: "claude",
  seq: 4,
  kind: "question" as const,
  data: {
    requestId,
    input: {
      questions: [
        {
          question: `${MULTI_TEXT}\n\n☐ 代码重构\n☐ 性能优化`,
          header: "提问",
          options: [],
        },
      ],
      extui: { method: "editor" },
    },
  },
});

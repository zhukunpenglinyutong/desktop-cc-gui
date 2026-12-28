import {
  KEY,
  QUESTION_TEXT,
  deps,
  questionEvent,
  settledEvent,
  cardRows,
  MULTI_TEXT,
  MULTI_TITLE,
  askToolRow,
  selectFrame,
  editorFrame,
} from "./question-test-fixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import { EMPTY_SESSION } from "./store/stream";
import { ASK_OTHER_OPTION, askLoops } from "./store/ask-loop";

describe("ask-user-question flow", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    useChatStore.setState({
      openTabs: [],
      active: null,
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          messages: [{ seq: 1, role: "user", text: "帮我做", ts: null }],
        },
      },
      streamingByKey: {},
    });
  });

  afterEach(() => {
    vi.clearAllMocks();
  });

  it("a question event appends one pending card", () => {
    handleEngineEvents([questionEvent()], deps());
    const rows = cardRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].question?.status).toBe("pending");
    expect(rows[0].question?.requestId).toBe("req-1");
    expect(rows[0].question?.runId).toBe("run-1");
    expect(rows[0].question?.questions[0].options).toHaveLength(2);
  });

  it("replayed frames for the same request id collapse into one card", () => {
    handleEngineEvents([questionEvent(), questionEvent()], deps());
    expect(cardRows()).toHaveLength(1);
  });

  it("answering sends the picked labels and flips the card", async () => {
    handleEngineEvents([questionEvent()], deps());
    const seq = cardRows()[0].seq;
    await useChatStore
      .getState()
      .respondToQuestion(KEY, seq, { [QUESTION_TEXT]: "B" });
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenCalledWith("run-1", "req-1", {
      [QUESTION_TEXT]: "B",
    });
    expect(cardRows()[0].question?.status).toBe("answered");
    expect(cardRows()[0].question?.answers).toEqual({ [QUESTION_TEXT]: "B" });
  });

  it("skipping sends null and records no answer", async () => {
    handleEngineEvents([questionEvent()], deps());
    const seq = cardRows()[0].seq;
    await useChatStore.getState().respondToQuestion(KEY, seq, null);
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenCalledWith("run-1", "req-1", null);
    expect(cardRows()[0].question?.status).toBe("dismissed");
    expect(cardRows()[0].question?.answers).toBeUndefined();
  });

  it("a settled event cancels a pending card", () => {
    handleEngineEvents([questionEvent()], deps());
    handleEngineEvents([settledEvent()], deps());
    expect(cardRows()[0].question?.status).toBe("cancelled");
  });
});

describe("multi-select ask rounds over the extension bridge", () => {

  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    askLoops.clear();
    useChatStore.setState({
      openTabs: [],
      active: null,
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          messages: [{ seq: 1, role: "user", text: "帮我做", ts: null }, askToolRow() as never],
        },
      },
      streamingByKey: {},
    });
  });

  afterEach(() => {
    askLoops.clear();
    vi.clearAllMocks();
  });

  it("marks a frame the ask tool declared multi and hides the runtime rows", () => {
    handleEngineEvents([selectFrame("q1", MULTI_TITLE)], deps());
    const rows = cardRows();
    expect(rows).toHaveLength(1);
    const specs = rows[0].question?.questions ?? [];
    expect(specs).toHaveLength(1);
    expect(specs[0].multiSelect).toBe(true);
    expect(specs[0].options.map((option) => option.label)).toEqual([
      "代码重构",
      "前端体验",
      "性能优化",
    ]);
  });

  it("one submit ends through the CLI's editor and never stacks a card", async () => {
    handleEngineEvents([selectFrame("q1", MULTI_TITLE)], deps());
    const seq = cardRows()[0].seq;
    await useChatStore.getState().respondToQuestion(KEY, seq, {
      [MULTI_TITLE]: ["代码重构", "性能优化"],
    });
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenLastCalledWith("run-1", "q1", {
      [MULTI_TEXT]: ASK_OTHER_OPTION,
    });
    expect(cardRows()[0].question?.status).toBe("answered");

    handleEngineEvents([editorFrame("q2")], deps());
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenLastCalledWith("run-1", "q2", {
      [MULTI_TEXT]: "代码重构, 性能优化",
    });
    const rows = cardRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].question?.status).toBe("answered");
    expect(rows[0].question?.answers).toEqual({
      [MULTI_TITLE]: ["代码重构", "性能优化"],
    });
  });

  it("resumes the same card when the CLI re-asks an unanswered round", () => {
    handleEngineEvents([selectFrame("q1", MULTI_TITLE)], deps());
    handleEngineEvents([selectFrame("q1b", MULTI_TITLE)], deps());
    const rows = cardRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].question?.status).toBe("pending");
    expect(rows[0].question?.requestId).toBe("q1b");
    const specs = rows[0].question?.questions ?? [];
    expect(specs[0].multiSelect).toBe(true);
    expect(specs[0].options.map((option) => option.label)).toEqual([
      "代码重构",
      "前端体验",
      "性能优化",
    ]);
  });

  it("re-sends the terminator when the CLI re-asks after a submit", async () => {
    handleEngineEvents([selectFrame("q1", MULTI_TITLE)], deps());
    await useChatStore.getState().respondToQuestion(KEY, cardRows()[0].seq, {
      [MULTI_TITLE]: ["代码重构"],
    });
    vi.mocked(ipc.answerQuestion).mockClear();
    handleEngineEvents([selectFrame("q2", `(1 selected) ${MULTI_TITLE}`)], deps());
    expect(cardRows()).toHaveLength(1);
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenLastCalledWith("run-1", "q2", {
      [MULTI_TEXT]: ASK_OTHER_OPTION,
    });
  });
});

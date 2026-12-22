import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc, type Message } from "@/lib/ipc";
import * as notifications from "@/lib/notifications";
import { QuestionDock } from "./components/QuestionDock";
import { QuestionCard, QuestionRecord } from "./components/QuestionCard";
import { SessionScope } from "./split/session-scope";
import { useChatStore } from "./store";
import { handleEngineEvents, type EngineEventDeps } from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION, runRouting } from "./store/stream";
import { ASK_OTHER_OPTION, askLoops } from "./store/ask-loop";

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

const KEY = sessionKey("claude", "s-1", "/tmp/ws");
const QUESTION_TEXT = "选哪个方案？";

function deps(): EngineEventDeps {
  return {
    set: useChatStore.setState,
    get: useChatStore.getState,
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}

function questionEvent(requestId = "req-1") {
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

function settledEvent(requestId = "req-1") {
  return {
    runId: "run-1",
    sessionId: "s-1",
    engine: "claude",
    seq: 2,
    kind: "question_settled" as const,
    data: { requestId },
  };
}

function cardRows() {
  return (useChatStore.getState().bySession[KEY]?.messages ?? []).filter(
    (m) => m.role === "question",
  );
}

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

const MULTI_TEXT = "你更关注哪个方向？（可多选）";
const MULTI_TITLE = `${MULTI_TEXT} (3/3)`;
const MULTI_OPTIONS = [
  { label: "代码重构", description: "重构" },
  { label: "前端体验", description: "体验" },
  { label: "性能优化", description: "性能" },
];

/** The persisted ask tool row: the only place multi-select is declared. */
const askToolRow = () => ({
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

const selectFrame = (requestId: string, title: string) => ({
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

const editorFrame = (requestId: string) => ({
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

describe("QuestionCard free-form Other", () => {
  const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
  actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;
  let container: HTMLDivElement;
  let root: Root;

  function cardMessage(
    multiSelect = false,
  ): Message & { question: NonNullable<Message["question"]> } {
    return {
      seq: 7,
      role: "question",
      text: QUESTION_TEXT,
      ts: null,
      question: {
        requestId: "req-9",
        runId: "run-9",
        toolUseId: null,
        questions: [
          {
            question: QUESTION_TEXT,
            header: "方案",
            multiSelect,
            options: [
              { label: "A", description: "方案 A" },
              { label: "B", description: "方案 B" },
            ],
          },
        ],
        status: "pending" as const,
      },
    } as Message & { question: NonNullable<Message["question"]> };
  }

  const buttonByText = (needle: string) =>
    [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes(needle),
    );

  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    void i18n.changeLanguage("zh");
    useChatStore.setState({
      openTabs: [],
      active: { engine: "claude", sessionId: "s-1", workspacePath: "/tmp/ws" },
      bySession: {
        [KEY]: { ...EMPTY_SESSION, messages: [cardMessage() as never] },
      },
      streamingByKey: {},
    });
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it.each([
    ["仅允许本次", { decision: "allow" }, "answered"],
    ["拒绝", null, "dismissed"],
  ] as const)("tool approval sends the explicit decision for %s", async (label, decision, status) => {
    const notify = vi.spyOn(notifications, "notifyQuestion").mockResolvedValue();
    const event = {
      ...questionEvent(),
      data: {
        requestId: "approval-1",
        permission: { toolName: "Bash", input: { command: "pwd" } },
      },
    };
    handleEngineEvents([event], deps());
    expect(notify).toHaveBeenCalledExactlyOnceWith(KEY, "Bash");
    notify.mockRestore();
    const message = cardRows().at(-1)!;
    act(() => root.render(<QuestionCard message={message} />));
    expect(container.textContent).toContain("Bash");
    expect(container.textContent).toContain("pwd");
    expect(container.querySelectorAll("button")).toHaveLength(2);
    await act(async () => buttonByText(label)?.click());
    expect(ipc.answerQuestion).toHaveBeenCalledExactlyOnceWith("run-1", "approval-1", decision);
    expect(cardRows().at(-1)?.question?.status).toBe("pending");
    const observer = useChatStore.getState().bySession;
    const settled = {
      ...settledEvent("approval-1"),
      data: { requestId: "approval-1", decision: decision?.decision ?? "deny" },
    };
    for (const client of [useChatStore.getState().bySession, observer]) {
      useChatStore.setState({ bySession: client });
      handleEngineEvents([settled], deps());
      expect(cardRows().at(-1)?.question?.status).toBe(status);
      expect(cardRows().at(-1)?.question?.permission).toEqual({ toolName: "Bash" });
    }
    act(() => root.render(<QuestionRecord message={cardRows().at(-1)!} />));
    expect(container.textContent).toContain("Bash");
    expect(container.textContent).not.toContain("pwd");
  });

  it("clears approval details when Stop finishes before the settle event", async () => {
    handleEngineEvents([{
      ...questionEvent(),
      data: { requestId: "stop-1", permission: { toolName: "Bash", input: { command: "pwd" } } },
    }], deps());
    act(() => root.render(<QuestionDock onStop={() => void useChatStore.getState().interrupt()} />));
    await act(async () => buttonByText("停止")!.click());
    handleEngineEvents([settledEvent("stop-1")], deps());
    expect(cardRows().at(-1)?.question?.status).toBe("cancelled");
    expect(cardRows().at(-1)?.question?.permission).toEqual({ toolName: "Bash" });
    expect(container.textContent).not.toContain("pwd");
  });

  it.each([
    ["commandExecution", { command: "gh api user", cwd: "/ws", reason: "Check login" }, "仅允许本次", "allow"],
    ["fileChange", { changes: [{ path: "/ws/a", kind: { type: "add" }, diff: "+a" }] }, "拒绝", "deny"],
    ["permissions", { permissions: { network: { enabled: true } } }, "仅允许本轮", "allow"],
  ] as const)("routes a Codex %s approval by request, even after history renumbers the row", async (toolName, input, label, decision) => {
    const sessionId = "codex-session";
    const active = { engine: "codex", sessionId: toolName === "commandExecution" ? null : sessionId, workspacePath: "/ws" };
    const initialKey = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const key = sessionKey(active.engine, sessionId, active.workspacePath);
    const runId = "codex-run-" + toolName;
    const requestId = "codex-approval-" + toolName;
    const event = {
      ...questionEvent(), engine: active.engine, sessionId, runId,
      data: { requestId, permission: { toolName, input } },
    };
    const rows = () => useChatStore.getState().bySession[key].messages;
    useChatStore.setState({ active, openTabs: [active], bySession: { [initialKey]: { ...EMPTY_SESSION } } });
    runRouting.set(runId, initialKey);
    try {
      handleEngineEvents([
        { ...event, sessionId: active.sessionId, kind: "session", data: sessionId },
        event, event,
      ], deps());
      expect(rows()).toHaveLength(1);
      const approval = rows()[0];
      act(() => root.render(<QuestionDock />));
      expect(container.textContent).toContain(toolName);
      expect(JSON.parse(container.querySelector("pre")!.textContent!)).toEqual(input);
      // A stale ordinary question must never submit a matching answer map to an approval.
      await useChatStore.getState().respondToQuestion(key, approval.seq, { decision: "allow" });
      expect(ipc.answerQuestion).not.toHaveBeenCalled();
      act(() => useChatStore.setState({ bySession: {
        [key]: { ...EMPTY_SESSION, messages: [
          { ...cardMessage(), seq: approval.seq },
          { ...approval, seq: 42, actionSeq: approval.seq },
        ] },
      } }));
      await act(async () => buttonByText(label)!.click());
      expect(ipc.answerQuestion).toHaveBeenCalledExactlyOnceWith(
        runId, requestId, decision === "allow" ? { decision } : null,
      );
      expect(rows()[1].question?.status).toBe("pending");
      act(() => handleEngineEvents([{
        ...settledEvent(), engine: active.engine, sessionId, runId, data: { requestId, decision },
      }, event], deps()));
      expect(rows()).toHaveLength(2);
      expect(rows()[0].question?.status).toBe("pending");
      expect(rows()[1].question?.status).toBe(decision === "allow" ? "answered" : "dismissed");
      expect(rows()[1].question?.permission?.input).toBeUndefined();
      expect(container.querySelector("pre")).toBeNull();
      if (toolName === "permissions") {
        act(() => root.render(<QuestionRecord message={rows()[1]} />));
        expect(container.textContent).toContain("本轮");
      }
    } finally {
      runRouting.delete(runId);
    }
  });

  it("ignores unknown Codex approval types and clears an interrupted request before late replies", () => {
    const active = { engine: "codex", sessionId: "interrupted", workspacePath: "/ws" };
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const runId = "codex-interrupted";
    const requestId = "codex-approval-stopped";
    const event = { ...questionEvent(), ...active, runId };
    const input = { command: "git ls-remote origin" };
    useChatStore.setState({ active, bySession: { [key]: { ...EMPTY_SESSION } } });
    handleEngineEvents([
      { ...event, data: { requestId: "unknown", permission: { toolName: "Bash", input } } },
      { ...event, data: { requestId, permission: { toolName: "commandExecution", input } } },
      { ...event, seq: 3, kind: "question_settled", data: { requestId } },
      { ...event, seq: 4, kind: "done", data: {} },
      { ...event, seq: 5, kind: "question_settled", data: { requestId, decision: "allow" } },
    ], deps());
    const rows = useChatStore.getState().bySession[key].messages;
    expect(rows).toHaveLength(1);
    expect(rows[0].question?.status).toBe("cancelled");
    expect(rows[0].question?.permission).toEqual({ toolName: "commandExecution" });
    expect(ipc.answerQuestion).not.toHaveBeenCalled();
  });

  it("renders directional controls literally in approval parameters", () => {
    handleEngineEvents([{
      ...questionEvent(),
      data: {
        requestId: "bidi-1",
        permission: { toolName: "Bash", input: { command: "pwd\u202e.txt" } },
      },
    }], deps());
    act(() => root.render(<QuestionCard message={cardRows().at(-1)!} />));
    expect(container.querySelector("pre")?.textContent).toContain("pwd\\u202e.txt");
    expect(container.querySelector("pre")?.textContent).not.toContain("\u202e");
  });

  it("preserves an ordinary answer when the CLI settles before IPC returns", async () => {
    handleEngineEvents([questionEvent()], deps());
    vi.mocked(ipc.answerQuestion).mockImplementationOnce(async () => {
      handleEngineEvents([settledEvent()], deps());
    });
    await useChatStore.getState().respondToQuestion(KEY, cardRows().at(-1)!.seq, {
      [QUESTION_TEXT]: "A",
    });
    expect(cardRows().at(-1)?.question?.status).toBe("answered");
  });

  it("queues same-turn approvals in arrival order and scrubs expired details", () => {
    const permissionEvent = (requestId: string, command: string) => ({
      ...questionEvent(),
      data: { requestId, permission: { toolName: "Bash", input: { command } } },
    });
    act(() => {
      handleEngineEvents([permissionEvent("first", "first command"),
        permissionEvent("second", "second command"), questionEvent("ordinary")], deps());
      root.render(<QuestionDock />);
    });
    expect(container.textContent).toContain("待审批 2 项");
    expect(container.textContent).toContain("first command");
    expect(container.textContent).not.toContain("second command");
    act(() => handleEngineEvents([settledEvent("first")], deps()));
    expect(container.textContent).toContain("待审批 1 项");
    expect(container.textContent).toContain("second command");
    expect(cardRows().find((m) => m.question?.requestId === "first")?.question?.permission)
      .toEqual({ toolName: "Bash" });
    act(() => handleEngineEvents([settledEvent("second")], deps()));
    expect(container.textContent).toContain(QUESTION_TEXT);
  });

  it.each(["session", "turn", "row"])("does not carry an unsubmitted choice into another %s", async (change) => {
    act(() => root.render(<QuestionDock />));
    act(() => buttonByText("A")!.click());
    expect(buttonByText("提交")!.disabled).toBe(false);

    // Each switch changes just one part of the identity. Both cards have
    // identical prompts, options and, where possible, request IDs.
    const next = cardMessage();
    const active = { ...useChatStore.getState().active! };
    if (change === "session") active.sessionId = "s-2";
    if (change === "turn") next.question.runId = "run-10";
    if (change === "row") {
      next.seq++;
      next.question.requestId = "req-10";
    }
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    act(() => useChatStore.setState((s) => ({
      active, bySession: { ...s.bySession, [key]: { ...EMPTY_SESSION, messages: [next] } },
    })));
    expect(buttonByText("A")!.getAttribute("aria-checked")).toBe("false");
    expect(buttonByText("提交")!.disabled).toBe(true);
    act(() => buttonByText("B")!.click());
    await act(async () => buttonByText("提交")!.click());
    expect(ipc.answerQuestion).toHaveBeenCalledExactlyOnceWith(
      next.question.runId, next.question.requestId, { [QUESTION_TEXT]: "B" },
    );
    expect(useChatStore.getState().bySession[key].messages[0].question?.status).toBe("answered");
    if (change === "session") expect(cardRows()[0].question?.status).toBe("pending");
  });

  it("keeps free text across focus changes and history renumbering only in the owning pane", () => {
    const owner = useChatStore.getState().active!;
    const other = { ...owner, sessionId: "s-2" };
    const dock = (session: typeof owner) => <SessionScope session={session}><QuestionDock /></SessionScope>;
    act(() => root.render(dock(owner)));
    const input = container.querySelector("input")!;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "自定义答案🙂");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const moved = { ...cardMessage(), seq: 42, actionSeq: 7 };
    act(() => useChatStore.setState({
      active: other,
      bySession: {
        [KEY]: { ...EMPTY_SESSION, messages: [moved] },
        "claude/s-2": { ...EMPTY_SESSION, messages: [cardMessage()] },
      },
    }));
    expect(container.querySelector("input")!.value).toBe("自定义答案🙂");
    act(() => root.render(dock(other)));
    expect(container.querySelector("input")!.value).toBe("");
    expect(ipc.answerQuestion).not.toHaveBeenCalled();
  });

  it("preserves selected labels when the OMP ask bridge refreshes a request ID in place", () => {
    const active = { engine: "omp", sessionId: "survey", workspacePath: "/tmp/ws" };
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const runId = "survey-run";
    const frame = (id: string) => ({
      ...selectFrame(id, MULTI_TITLE), engine: active.engine, sessionId: active.sessionId, runId,
    });
    try {
      useChatStore.setState({ active, bySession: { [key]: { ...EMPTY_SESSION, messages: [askToolRow()] } } });
      handleEngineEvents([frame("first")], deps());
      act(() => root.render(<QuestionDock />));
      act(() => buttonByText("前端体验")!.click());
      act(() => handleEngineEvents([frame("refreshed")], deps()));
      expect(useChatStore.getState().bySession[key].messages.at(-1)?.question?.requestId).toBe("refreshed");
      expect(buttonByText("前端体验")!.getAttribute("aria-checked")).toBe("true");
      expect(buttonByText("提交")!.disabled).toBe(false);
    } finally {
      askLoops.delete(key);
      runRouting.delete(runId);
    }
  });

  it("does not borrow a previous turn's in-flight approval state for a reused request ID", async () => {
    const pending = Promise.withResolvers<void>();
    vi.mocked(ipc.answerQuestion).mockReturnValueOnce(pending.promise);
    const show = (runId: string) => {
      const approval = cardMessage();
      approval.question.runId = runId;
      approval.question.permission = { toolName: "Edit", input: {} };
      useChatStore.setState({ bySession: { [KEY]: { ...EMPTY_SESSION, messages: [approval] } } });
    };
    show("old");
    act(() => root.render(<QuestionDock />));
    act(() => buttonByText("拒绝")!.click());
    expect(buttonByText("拒绝")!.disabled).toBe(true);
    act(() => show("current"));
    expect(buttonByText("拒绝")!.disabled).toBe(false);
    await act(async () => pending.resolve());
    expect(ipc.answerQuestion).toHaveBeenCalledExactlyOnceWith("old", "req-9", null);
    expect(cardRows()[0].question?.status).toBe("pending");
  });

  it("a single-select question offers the free-form input; a multi-select one does not", () => {
    act(() => root.render(<QuestionCard message={cardMessage() as never} />));
    expect(container.querySelector("input")).toBeTruthy();
    act(() => root.render(<QuestionCard message={cardMessage(true) as never} />));
    expect(container.querySelector("input")).toBeFalsy();
  });

  it("uses a circular radio marker for single-select and a square checkbox for multi-select", async () => {
    act(() => root.render(<QuestionCard message={cardMessage() as never} />));
    await act(async () => {
      buttonByText("A")!.click();
    });
    const singleMarker = buttonByText("A")!.firstElementChild as HTMLElement;
    expect(singleMarker.classList.contains("rounded-full")).toBe(true);
    expect(singleMarker.firstElementChild?.classList.contains("rounded-full")).toBe(true);

    act(() => root.render(<QuestionCard message={cardMessage(true) as never} />));
    const multiMarker = buttonByText("A")!.firstElementChild as HTMLElement;
    expect(multiMarker.classList.contains("rounded-full")).toBe(false);
  });

  it("hides Submit on a multi-select question that is not the last question", async () => {
    const message = cardMessage(true);
    message.question.questions.push({
      question: "第二题",
      header: "后续",
      options: [{ label: "C" }],
    });
    act(() => root.render(<QuestionCard message={message as never} />));
    expect(buttonByText("提交")).toBeFalsy();

    await act(async () => {
      buttonByText("A")!.click();
    });
    expect(buttonByText("提交")).toBeFalsy();
    expect(buttonByText("确认本题并继续")).toBeTruthy();

    await act(async () => {
      buttonByText("确认本题并继续")!.click();
    });
    expect(buttonByText("提交")).toBeTruthy();
  });

  it("keeps Submit available on the final multi-select question", async () => {
    act(() => root.render(<QuestionCard message={cardMessage(true) as never} />));
    expect(buttonByText("提交")).toBeTruthy();
    await act(async () => {
      buttonByText("A")!.click();
    });
    expect(buttonByText("提交")!.disabled).toBe(false);
  });

  it("typing a custom answer and confirming sends the free text", async () => {
    act(() => root.render(<QuestionCard message={cardMessage() as never} />));
    const input = container.querySelector("input")!;
    const setter = Object.getOwnPropertyDescriptor(
      HTMLInputElement.prototype,
      "value",
    )!.set!;
    await act(async () => {
      setter.call(input, "用 C 方案");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {
      buttonByText("提交")!.click();
    });
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenCalledWith("run-9", "req-9", {
      [QUESTION_TEXT]: "用 C 方案",
    });
  });

  it("does not offer free text when the protocol only accepts declared options", () => {
    const message = cardMessage();
    Object.assign(message.question.questions[0], { allowOther: false });
    act(() => root.render(<QuestionCard message={message as never} />));
    expect(container.querySelector("input")).toBeNull();
    expect(buttonByText("A")).toBeTruthy();
  });

  it("keeps identically worded fields distinct and omits a blank optional field", async () => {
    const message = cardMessage();
    const city = { ...message.question.questions[0], required: true };
    message.question.questions = [
      { ...city, answerKey: "start", header: "出发地" },
      { ...city, answerKey: "end", header: "目的地" },
      { ...city, answerKey: "note", header: "备注", required: false },
    ];
    act(() => root.render(<QuestionCard message={message} />));
    await act(async () => buttonByText("A")!.click());
    expect(container.textContent).toContain("目的地");
    expect(buttonByText("提交")!.disabled).toBe(true);
    await act(async () => buttonByText("B")!.click());
    expect(buttonByText("提交")!.disabled).toBe(false);
    await act(async () => buttonByText("提交")!.click());
    expect(ipc.answerQuestion).toHaveBeenCalledWith("run-9", "req-9", { start: "A", end: "B" });
  });

  it("an option pick replaces the typed answer (single select)", async () => {
    act(() => root.render(<QuestionCard message={cardMessage() as never} />));
    await act(async () => {
      buttonByText("A")!.click();
    });
    await act(async () => {
      buttonByText("提交")!.click();
    });
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenCalledWith("run-9", "req-9", {
      [QUESTION_TEXT]: "A",
    });
  });

  it("re-picking a chosen option deselects it and blocks submit", async () => {
    act(() => root.render(<QuestionCard message={cardMessage() as never} />));
    await act(async () => {
      buttonByText("A")!.click();
    });
    expect(container.querySelector('[aria-checked="true"]')).toBeTruthy();
    expect((buttonByText("提交") as HTMLButtonElement).disabled).toBe(false);

    await act(async () => {
      buttonByText("A")!.click();
    });
    expect(container.querySelector('[aria-checked="true"]')).toBeFalsy();
    expect((buttonByText("提交") as HTMLButtonElement).disabled).toBe(true);

    await act(async () => {
      buttonByText("B")!.click();
    });
    await act(async () => {
      buttonByText("提交")!.click();
    });
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenCalledWith("run-9", "req-9", {
      [QUESTION_TEXT]: "B",
    });
  });

  it("a multi-select round picked on the card answers the CLI's editor", async () => {
    askLoops.clear();
    useChatStore.setState({
      bySession: {
        [KEY]: { ...EMPTY_SESSION, messages: [askToolRow() as never] },
      },
    });
    handleEngineEvents([selectFrame("card-q1", MULTI_TITLE)], deps());
    act(() => root.render(<QuestionCard message={cardRows()[0]} />));
    await act(async () => {
      buttonByText("代码重构")!.click();
    });
    await act(async () => {
      buttonByText("性能优化")!.click();
    });
    await act(async () => {
      buttonByText("提交")!.click();
    });
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenLastCalledWith("run-1", "card-q1", {
      [MULTI_TEXT]: ASK_OTHER_OPTION,
    });
    handleEngineEvents([editorFrame("card-q2")], deps());
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenLastCalledWith("run-1", "card-q2", {
      [MULTI_TEXT]: "代码重构, 性能优化",
    });
    expect(cardRows()).toHaveLength(1);
  });

  it("answering a question walks to the next one, and submit waits for the rest", async () => {
    const option = (label: string, description: string) => ({ label, description });
    const message = {
      seq: 7,
      role: "question",
      text: "Q1",
      ts: null,
      question: {
        requestId: "req-3p",
        runId: "run-3p",
        toolUseId: null,
        questions: [
          { question: "Q1", header: "一", multiSelect: false, options: [option("A", "甲"), option("B", "乙")] },
          { question: "Q2", header: "二", multiSelect: false, options: [option("A", "甲"), option("B", "乙")] },
          { question: "Q3", header: "三", multiSelect: false, options: [option("A", "甲"), option("B", "乙")] },
        ],
        status: "pending" as const,
      },
    };
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION, messages: [message as never] } },
    });
    act(() => root.render(<QuestionCard message={message as never} />));
    expect(container.textContent).toContain("1/3");
    expect(container.textContent).toContain("还有 3 题未作答");
    expect((buttonByText("提交") as HTMLButtonElement).disabled).toBe(true);
    await act(async () => {
      buttonByText("A")!.click();
    });
    expect(container.textContent).toContain("2/3");
    expect(container.textContent).toContain("还有 2 题未作答");
    await act(async () => {
      buttonByText("A")!.click();
    });
    expect(container.textContent).toContain("3/3");
    expect((buttonByText("提交") as HTMLButtonElement).disabled).toBe(true);
    await act(async () => {
      buttonByText("B")!.click();
    });
    // The last answer stays put: submit is one click away right there.
    expect(container.textContent).toContain("3/3");
    expect(container.textContent).toContain("使用 Tab / 上下键选择，回车或空格选中");
    expect((buttonByText("提交") as HTMLButtonElement).disabled).toBe(false);
    await act(async () => {
      buttonByText("提交")!.click();
    });
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenLastCalledWith("run-3p", "req-3p", {
      Q1: "A",
      Q2: "A",
      Q3: "B",
    });
  });

  it("confirms a multi-select answer before moving to the next unanswered question", async () => {
    const message = {
      seq: 7,
      role: "question",
      text: "Q1",
      ts: null,
      question: {
        requestId: "req-multi",
        runId: "run-multi",
        questions: [
          {
            question: "Q1",
            header: "一",
            multiSelect: true,
            options: [{ label: "A" }, { label: "B" }],
          },
          {
            question: "Q2",
            header: "二",
            multiSelect: false,
            options: [{ label: "A" }, { label: "B" }],
          },
        ],
        status: "pending" as const,
      },
    } as Message;
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION, messages: [message as never] } },
    });
    act(() => root.render(<QuestionCard message={message as never} />));
    await act(async () => buttonByText("A")!.click());
    expect(buttonByText(i18n.t("chat.questionConfirmAndContinue"))).toBeTruthy();
    expect(buttonByText(i18n.t("chat.questionSubmit"))).toBeFalsy();

    await act(async () =>
      buttonByText(i18n.t("chat.questionConfirmAndContinue"))!.click(),
    );
    expect(container.textContent).toContain("2/2");
    expect(container.querySelector('[aria-checked="true"]')).toBeFalsy();
    await act(async () => buttonByText("B")!.click());
    await act(async () => buttonByText(i18n.t("chat.questionSubmit"))!.click());
    expect(vi.mocked(ipc.answerQuestion)).toHaveBeenLastCalledWith("run-multi", "req-multi", {
      Q1: ["A"],
      Q2: "B",
    });
  });

});

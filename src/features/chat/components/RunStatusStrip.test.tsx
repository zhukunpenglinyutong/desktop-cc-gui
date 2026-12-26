import { act, Profiler } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { useChatStore } from "../store";
import { useGitStore } from "@/features/git/store";
import { handleEngineEvents } from "../store/engine-events";
import { sessionKey } from "../store/persistence";
import { EMPTY_SESSION, routeRun, untrackRun } from "../store/stream";
import { ConversationWorkspace, RunStatusStrip } from "./RunStatusStrip";
import { deriveTodoList } from "./agent-task-steps";
import { AGENT_STATUS_ROLE, ipc, type Message, type TodosPayload } from "@/lib/ipc";

// React's act() environment flag — a well-known global the runtime can't
// validate, so a named cast with no narrowing is the right boundary.
const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

const KEY = "test-session";
const WS = "/ws";

function msg(seq: number, role: string, text: string, path?: string): Message {
  return { seq, role, text, path: path ?? null, ts: null };
}
function todoMsg(seq: number, todos: TodosPayload): Message {
  return { seq, role: "tool", text: "todo", ts: null, todos };
}

/** Turn with one active subagent spawn and one edit to /ws/src/a.ts. */
const TURN: Message[] = [
  msg(1, "user", "fix the tests"),
  msg(2, "tool", "task · Dispatching 10 parallel fix agents"),
  msg(3, "tool", "edit_file", "/ws/src/a.ts"),
];

function seed(messages: Message[], streaming: boolean, key = KEY) {
  useChatStore.setState({
    bySession: { [key]: { ...EMPTY_SESSION, messages, streaming } },
  });
}

let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  localStorage.clear();
  await i18n.changeLanguage("zh");
  useChatStore.setState({ bySession: {} });
  useGitStore.setState({
    statusByWorkspace: {
      [WS]: {
        branch: "main",
        staged: [],
        unstaged: [{ path: "src/a.ts", status: "M", additions: 10, deletions: 2 }],
        untracked: [],
      },
    },
    // Strip must not hit IPC in tests.
    refresh: async () => {},
  });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

async function renderStrip() {
  await act(async () => {
    root.render(<RunStatusStrip sessionKey={KEY} engine="pi" workspacePath={WS} />);
  });
}

async function click(el: Element) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

function pill(label: string): Element {
  const found = [...container.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find(
    (el) => el.textContent?.includes(label),
  );
  expect(found, `pill ${label}`).toBeTruthy();
  return found!;
}

describe("RunStatusStrip", () => {
  it("isolates recent tool activity by dispatch, caps history and keeps the parent transcript intact", async () => {
    const run = { engine: "claude", sessionId: KEY, runId: "agent-feed" };
    const key = sessionKey(run.engine, run.sessionId, WS);
    seed([msg(1, "user", "inspect")], true, key);
    routeRun(run.runId, key);
    try {
      const deps = {
        set: useChatStore.setState, get: useChatStore.getState, drainQueue: vi.fn(),
        markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
      };
      const start = (seq: number, toolCallId: string, description: string) => ({
        ...run, seq, kind: "message" as const,
        data: { role: "tool", text: "Agent", toolCallId, args: { description } },
      });
      handleEngineEvents([
        start(1, "alpha", "UI"),
        start(2, "beta", "Tests"),
        ...Array.from({ length: 15 }, (_, i) => ({
          ...run, seq: i + 3, kind: "agent_activity" as const,
          data: { callId: i === 14 ? "missing" : "alpha", action: "Read " + i },
        })),
      ], deps);
      const rows = useChatStore.getState().bySession[key].messages;
      expect(rows).toHaveLength(3);
      expect(rows[1].agentActions).toHaveLength(12);
      expect(rows[2].agentActions).toBeUndefined();
      await act(async () => root.render(<ConversationWorkspace>
        <RunStatusStrip sessionKey={key} engine="claude" workspacePath={WS} />
      </ConversationWorkspace>));
      const rail = container.querySelector("aside")!;
      expect(rail.querySelectorAll("[data-agent-step-key]")).toHaveLength(2);
      expect(rail.textContent).toContain("Read 13");
      const divider = rail.querySelector('[role="separator"]')!;
      await act(async () => {
        divider.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
      });
      expect(divider.getAttribute("aria-valuenow")).toBe("304");
      await click(rail.querySelector("[data-agent-step-key]")!);
      expect(rail.querySelectorAll("ol li")).toHaveLength(12);

      // A failed dispatch can settle without a tool result while its sibling runs.
      await act(async () => handleEngineEvents([
        { ...run, seq: 18, kind: "agent_activity", data: { callId: "alpha", settled: true } },
      ], deps));
      expect(pill("子代理").textContent).toContain("1/2");
      expect(rail.querySelectorAll("[data-agent-step-key]")).toHaveLength(1);
      expect(rail.querySelector("[data-agent-step-key]")?.textContent).toContain("Tests");
      const settled = useChatStore.getState().bySession[key].messages;
      expect(settled).toHaveLength(3);
      expect(settled[1].agentSettled).toBe(true);
      await act(async () => seed(settled, false, key));
      expect(container.querySelector("aside")).toBeNull();
    } finally {
      untrackRun(run.runId);
    }
  });

  it("keeps a stopped Claude agent off the rail as a remote turn starts with Read", async () => {
    const messages = [msg(1, "user", "inspect"), { ...msg(2, "tool", "Agent"), toolCallId: "alpha" }];
    seed(messages, false);
    await act(async () => root.render(<ConversationWorkspace>
      <RunStatusStrip sessionKey={KEY} engine="claude" workspacePath={WS} />
    </ConversationWorkspace>));
    expect(pill("子代理").textContent).toContain("1/1");
    // Even while the coalesced history still ends at the stopped dispatch,
    // the session already knows the observed turn.
    const remote = { ...EMPTY_SESSION, messages, streaming: true, observedTurn: 7 };
    await act(async () => useChatStore.setState({ bySession: { [KEY]: remote } }));
    expect(container.querySelector("aside")).toBeNull();
    expect(pill("子代理").textContent).toContain("1/1");
    const read = { ...msg(3, "tool", "Read"), observedTurn: 7 };
    await act(async () => useChatStore.setState({
      bySession: { [KEY]: { ...remote, messages: [...messages, read] } },
    }));
    expect(container.querySelector("aside")).toBeNull();
    expect(pill("子代理").textContent).toContain("1/1");
  });

  it("uses the new local prompt immediately after Stop within the coalescing window", async () => {
    const rows = [msg(1, "user", "inspect"), { ...msg(2, "tool", "Agent"), toolCallId: "alpha" }];
    seed([], false);
    await act(async () => root.render(<ConversationWorkspace>
      <RunStatusStrip sessionKey={KEY} engine="claude" workspacePath={WS} />
    </ConversationWorkspace>));
    await act(async () => seed(rows, true));
    expect(container.querySelector("aside")).not.toBeNull();
    await act(async () => seed(rows, false));
    await act(async () => seed([...rows, msg(3, "user", "next")], true));
    expect(container.querySelector("aside")).toBeNull();
    expect(pill("子代理").textContent).toContain("1/1");
  });

  it("does not show a previous call when React batches Stop and the next send into one render", async () => {
    const rows = [msg(1, "user", "inspect"), { ...msg(2, "tool", "Agent"), toolCallId: "a" }];
    seed([], false);
    await act(async () => root.render(<ConversationWorkspace>
      <RunStatusStrip sessionKey={KEY} engine="claude" workspacePath={WS} />
    </ConversationWorkspace>));
    await act(async () => seed(rows, true));
    expect(container.querySelector("aside")).not.toBeNull();
    await act(async () => {
      seed(rows, false);
      useChatStore.setState({ bySession: { [KEY]: {
        ...EMPTY_SESSION, messages: [...rows, msg(3, "user", "next")],
        streaming: true, settledRunIds: ["old-run"], turnStartedAt: Date.now(),
      } } });
    });
    expect(container.querySelector("aside")).toBeNull();
    expect(pill("子代理").textContent).toContain("1/1");
  });

  it.each(["pointercancel", "blur", "lostpointercapture"])("rolls back an agent rail drag on %s", async (reason) => {
    seed([msg(1, "tool", "Agent")], true);
    await act(async () => root.render(<ConversationWorkspace>
      <RunStatusStrip sessionKey={KEY} engine="claude" workspacePath={WS} />
    </ConversationWorkspace>));
    const rail = container.querySelector("aside")!;
    const handle = rail.querySelector<HTMLElement>('[role="separator"]')!;
    handle.setPointerCapture = vi.fn();
    function pointer(type: string, clientX: number, id = 1) {
      const e = new MouseEvent(type, { bubbles: true, clientX });
      Object.defineProperty(e, "pointerId", { value: id });
      act(() => { handle.dispatchEvent(e); });
    }
    pointer("pointerdown", 712);
    pointer("pointermove", 670);
    expect(rail.style.width).toBe("330px");
    pointer("pointercancel", 670, 2);
    if (reason === "blur") act(() => { window.dispatchEvent(new Event("blur")); });
    else pointer(reason, 670);
    pointer("pointermove", 650);
    expect(rail.style.width).toBe("288px");
    expect(rail.classList.contains("transition-[width]")).toBe(true);
    pointer("pointerdown", 712);
    pointer("pointermove", 680);
    pointer("pointerup", 660);
    pointer("lostpointercapture", 660);
    expect(rail.style.width).toBe("340px");
  });

  it("does not reread a completed edit payload when assistant text grows", async () => {
    const readContent = vi.fn(() => "one\ntwo");
    const tool: Message = {
      ...msg(1, "tool", "edit_file", "/ws/src/a.ts"),
      args: { get content() { return readContent(); } },
    };
    seed([tool], true);
    await renderStrip();
    const reads = readContent.mock.calls.length;
    expect(reads).toBeGreaterThan(0);
    await act(async () => seed([tool, msg(2, "assistant", "more text")], true));
    expect(readContent).toHaveBeenCalledTimes(reads);
    await act(async () => seed([tool, msg(2, "assistant", "more text still arriving")], true));
    expect(readContent).toHaveBeenCalledTimes(reads);
  });

  it("restores older subagents with their session after switching and reopening", async () => {
    const brief = "# Target\nReview relay recovery.\n# Acceptance\nReconnect without toggling.";
    const history: Message[] = [
      msg(1, "user", "Review the relay"),
      {
        ...msg(2, "tool", "task · Reviewing relay"),
        args: { tasks: [{ name: "SavedReviewer", agent: "reviewer", task: brief }] },
      },
      {
        ...msg(3, "tool", "hub · Waiting for review"),
        args: { op: "wait" },
        result: { details: { jobs: [{ id: "SavedReviewer", status: "completed" }] } },
      },
    ];
    const savedPage = {
      messages: [msg(201, "user", "Continue later"), msg(202, "assistant", "Ready")],
      nextBefore: 201,
      subagentHistory: history,
    };
    vi.spyOn(ipc, "loadSessionPage").mockImplementation(async (_engine, id, _limit, before) =>
      structuredClone(id === "saved" ? before ? {
        messages: history,
        nextBefore: null,
        subagentHistory: [],
      } : savedPage : {
        messages: [msg(1, "user", "Unrelated session")],
        nextBefore: null,
        subagentHistory: [],
      }),
    );
    // selectSession also reads plan reviews; unmocked it would dial the web
    // bridge and hang whenever something else listens on the test origin.
    vi.spyOn(ipc, "listPlanReviews").mockResolvedValue([]);
    const open = async (id: string) => {
      await act(async () => {
        await useChatStore.getState().selectSession("omp", id, WS);
        root.render(<RunStatusStrip key={id} sessionKey={`omp/${id}`} engine="omp" workspacePath={WS} />);
      });
    };

    await open("saved");
    await click(pill("子代理"));
    const row = container.querySelector<HTMLButtonElement>("[data-agent-step-key]")!;
    expect(row.textContent).toContain("SavedReviewer");
    expect(row.textContent).toContain("reviewer");
    expect(row.textContent).toContain("已完成");
    await click(row);
    expect(container.querySelector("[data-testid='subagent-detail-overlay'] pre")?.textContent).toBe(brief);

    await open("other");
    expect(container.querySelector("[data-testid='run-status-strip']")).toBeNull();
    await open("saved");
    expect(pill("子代理").textContent).toContain("1/1");

    // Drop all frontend session state: reopening must reconstruct from history.
    await act(async () => {
      root.unmount();
      useChatStore.setState({ bySession: {}, active: null });
    });
    root = createRoot(container);
    await open("saved");
    await click(pill("子代理"));
    const restored = container.querySelector<HTMLButtonElement>("[data-agent-step-key]")!;
    expect(restored.textContent).toContain("SavedReviewer");
    expect(restored.textContent).toContain("已完成");
    await click(restored);
    expect(container.querySelector("[data-testid='subagent-detail-overlay'] pre")?.textContent).toBe(brief);

    await act(async () => {
      await useChatStore.getState().loadEarlier();
    });
    await click(container.querySelector("[aria-label='返回子代理列表']")!);
    expect(pill("子代理").textContent).toContain("1/1");
    expect(container.querySelectorAll("[data-agent-step-key]")).toHaveLength(1);
    await act(async () => {
      useChatStore.setState((state) => {
        const session = state.bySession["omp/saved"];
        return {
          bySession: {
            ...state.bySession,
            "omp/saved": {
              ...session,
              streaming: true,
              messages: [...session.messages, {
                ...msg(203, "tool", "hub · Resuming saved reviewer"),
                args: { op: "wait" },
                result: { details: { jobs: [{ id: "SavedReviewer", status: "running" }] } },
              }],
            },
          },
        };
      });
    });
    // The strip coalesces its session-wide folds; a structural row lands on
    // the trailing edge, at most one refresh window later.
    await act(async () => {
      const { promise, resolve } = Promise.withResolvers<void>();
      setTimeout(resolve, 260);
      await promise;
    });
    expect(container.querySelector("[data-agent-step-key]")?.textContent).toContain("运行中");
    expect(pill("子代理").textContent).toContain("0/1");
  });

  it("moves focus into the subagent detail and back to its row", async () => {
    seed(TURN, true);
    await renderStrip();
    await click(pill("子代理"));

    const row = container.querySelector<HTMLButtonElement>("[data-agent-step-key]")!;
    await click(row);
    const back = container.querySelector<HTMLButtonElement>("[aria-label='返回子代理列表']");
    expect(document.activeElement).toBe(back);

    await click(back!);
    const restored = container.querySelector<HTMLButtonElement>(
      `[data-agent-step-key="${row.dataset.agentStepKey}"]`,
    );
    expect(document.activeElement).toBe(restored);
  });

  it("renders subagent count and edited git stats as pills", async () => {
    seed(TURN, true);
    await renderStrip();
    expect(pill("子代理").textContent).toContain("0/1");
    // The +/− numbers render as odometer digit columns, so the pill's text
    // content is the 0-9 strip: read the semantic value instead.
    const edited = pill("已编辑");
    const additions = edited.querySelector("[data-testid='run-status-edit-additions']");
    const deletions = edited.querySelector("[data-testid='run-status-edit-deletions']");
    expect(additions?.getAttribute("aria-label")).toBe("+10");
    expect(additions?.getAttribute("data-value")).toBe("10");
    expect(deletions?.getAttribute("aria-label")).toBe("−2");
    expect(deletions?.getAttribute("data-value")).toBe("2");
  });

  it("does not add Git's fallback to a settled diff on an alias of the same file", async () => {
    seed([{
      ...msg(1, "tool", "edit", "src/a.ts"),
      result: { details: { perFileResults: [
        { path: "src/a.ts" }, { path: "/ws/src/a.ts", diff: "+one" },
      ] } },
    }], false);
    await renderStrip();
    const edited = pill("已编辑");
    expect(edited.querySelector("[data-testid='run-status-edit-additions']")?.getAttribute("data-value")).toBe("1");
    await click(edited);
    expect(container.querySelectorAll("[data-testid='run-status-files'] li")).toHaveLength(1);
  });

  it("opens panels single-open above the strip and closes on Esc", async () => {
    seed(TURN, true);
    await renderStrip();

    await click(pill("子代理"));
    expect(container.querySelector("[data-testid='run-status-subagents']")?.textContent).toContain(
      "运行中",
    );

    // Single-open: switching pills swaps the panel.
    await click(pill("已编辑"));
    expect(container.querySelector("[data-testid='run-status-subagents']")).toBeNull();
    expect(container.querySelector("[data-testid='run-status-files']")?.textContent).toContain(
      "a.ts",
    );

    // Same pill toggles closed…
    await click(pill("已编辑"));
    expect(container.querySelector("[data-testid='run-status-files']")).toBeNull();

    // …and Esc collapses an open panel.
    await click(pill("子代理"));
    expect(container.querySelector("[data-testid='run-status-subagents']")).not.toBeNull();
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(container.querySelector("[data-testid='run-status-subagents']")).toBeNull();
  });

  it("chrome toggle hides the pill row and persists across remounts", async () => {
    seed(TURN, true);
    await renderStrip();
    await click(container.querySelector("[aria-label='收起运行状态']")!);
    expect(container.querySelector('[role="tab"]')).toBeNull();
    expect(localStorage.getItem("ccgui.chat.runStatusChromeOpen")).toBe("0");

    await act(async () => root.unmount());
    root = createRoot(container);
    await renderStrip();
    expect(container.querySelector('[role="tab"]')).toBeNull();
    expect(container.querySelector("[aria-label='展开运行状态']")).not.toBeNull();
  });

  it("freezes counts and shows 已完成 once the turn settles", async () => {
    seed(TURN, true);
    await renderStrip();
    await act(async () => {
      seed(TURN, false);
    });
    expect(pill("子代理").textContent).toContain("1/1");
    await click(pill("子代理"));
    expect(container.querySelector("[data-testid='run-status-subagents']")?.textContent).toContain(
      "已完成",
    );
    expect(container.querySelector("[data-testid='run-status-subagents']")?.textContent).not.toContain(
      "运行中",
    );
  });

  it("settles a running subagent pill from a hidden transcript status delivery", async () => {
    const messages: Message[] = [
      msg(1, "user", "run worker"),
      {
        ...msg(2, "tool", "task · Dispatching worker"),
        args: { tasks: [{ name: "Worker", agent: "task", task: "Write tests" }] },
      },
    ];
    const runningDelivery: Message = {
      seq: 3,
      role: AGENT_STATUS_ROLE,
      text: "",
      ts: null,
      result: { details: { jobs: [{ jobId: "Worker", status: "running" }] } },
    };
    const completedDelivery: Message = {
      ...runningDelivery,
      seq: 4,
      result: { details: { jobs: [{ jobId: "Worker", status: "completed" }] } },
    };
    seed([...messages, runningDelivery], true);
    await renderStrip();
    expect(pill("子代理").textContent).toContain("0/1");

    await act(async () => seed([...messages, runningDelivery, completedDelivery], true));
    expect(pill("子代理").textContent).toContain("1/1");
    await click(pill("子代理"));
    const panel = container.querySelector("[data-testid='run-status-subagents']")?.textContent;
    expect(panel).toContain("已完成");
    expect(panel).not.toContain("运行中");
  });

  it("renders nothing when the turn has no subagents or edits", async () => {
    seed([msg(1, "user", "hi"), msg(2, "assistant", "hello")], false);
    await renderStrip();
    expect(container.querySelector("[data-testid='run-status-strip']")).toBeNull();
  });
  it("ignores write-tool rows targeting device endpoints, not files", async () => {
    seed(
      [msg(1, "user", "hi"), msg(2, "tool", "write", "xd://browser"), msg(3, "tool", "edit_file", "/ws/src/a.ts")],
      false,
    );
    await renderStrip();
    await click(pill("已编辑"));
    const files = container.querySelector("[data-testid='run-status-files']");
    expect(files?.textContent).toContain("a.ts");
    expect(files?.textContent).not.toContain("browser");
  });
  it("keeps files edited in earlier turns (session-scoped, no expiry)", async () => {
    seed(
      [
        msg(1, "user", "first turn"),
        msg(2, "tool", "edit_file", "/ws/src/old.ts"),
        msg(3, "assistant", "done"),
        msg(4, "user", "second turn"),
        msg(5, "assistant", "no edits this turn"),
      ],
      false,
    );
    await renderStrip();
    await click(pill("已编辑"));
    expect(container.querySelector("[data-testid='run-status-files']")?.textContent).toContain(
      "old.ts",
    );
  });
  it("folds todo snapshots and patches into the 任务 pill", async () => {
    seed(
      [
        msg(1, "user", "do work"),
        todoMsg(2, {
          replace: true,
          items: [
            { content: "定位根因", status: "pending" },
            { content: "修复", status: "pending" },
            { content: "回归验证", status: "pending" },
          ],
        }),
        todoMsg(3, { replace: false, items: [{ content: "定位根因", status: "complete" }] }),
        todoMsg(4, { replace: false, items: [{ content: "修复", status: "active" }] }),
      ],
      true,
    );
    await renderStrip();
    expect(pill("任务").textContent).toContain("1/3");
    await click(pill("任务"));
    const panel = container.querySelector("[data-testid='run-status-todos']")?.textContent;
    expect(panel).toContain("定位根因");
    expect(panel).toContain("已完成");
    expect(panel).toContain("运行中");
    expect(panel).toContain("待处理");
  });

  it("a later replace snapshot resets the list; dropped patches remove items", async () => {
    const folded = deriveTodoList([
      todoMsg(1, {
        replace: true,
        items: [
          { content: "a", status: "pending" },
          { content: "b", status: "pending" },
        ],
      }),
      todoMsg(2, { replace: false, items: [{ content: "a", status: "dropped" }] }),
      todoMsg(3, { replace: true, items: [{ content: "c", status: "complete" }] }),
    ]);
    expect(folded).toEqual([{ content: "c", status: "complete" }]);
  });

  it("extracts subagent type and description with breathing light indicator", async () => {
    const subagentTurn: Message[] = [
      msg(1, "user", "run architecture analysis"),
      {
        seq: 2,
        role: "tool",
        text: "Agent",
        ts: null,
        args: {
          subagent_type: "architect",
          description: "分析系统设计与模块划分",
        },
      },
    ];

    seed(subagentTurn, true);
    await renderStrip();

    expect(pill("子代理").textContent).toContain("0/1");
    // In running state, breathing light animation is rendered
    expect(container.querySelector(".animate-ping")).not.toBeNull();

    await click(pill("子代理"));
    const panel = container.querySelector("[data-testid='run-status-subagents']")?.textContent;
    expect(panel).toContain("architect");
    expect(panel).toContain("分析系统设计与模块划分");
    expect(panel).toContain("运行中");
  });

  it("opens a subagent's full assignment inside the existing panel", async () => {
    const assignment = "# Target\nOwn relay.rs only.\n# Acceptance\nOutages recover without toggling.";
    seed([
      msg(1, "user", "delegate"),
      {
        seq: 2,
        role: "tool",
        text: "task · Dispatching relay worker",
        ts: null,
        args: { tasks: [{ agent: "task", name: "RelayRecovery", task: assignment }] },
      },
    ], true);
    await renderStrip();
    await click(pill("子代理"));
    await click(container.querySelector("[data-agent-step-key]")!);

    const panel = container.querySelector("[data-testid='run-status-subagents']");
    expect(panel?.textContent).toContain("RelayRecovery");
    expect(panel?.textContent).toContain("Own relay.rs only.");
    expect(panel?.textContent).toContain("Outages recover without toggling.");
    expect(panel?.querySelector("[data-testid='subagent-detail-overlay']")).not.toBeNull();
  });

  it("keeps subagents from earlier turns visible in completed state", async () => {
    const multiTurn: Message[] = [
      msg(1, "user", "turn 1: run subagent"),
      {
        seq: 2,
        role: "tool",
        text: "Agent",
        ts: null,
        args: {
          subagent_type: "code-reviewer",
          description: "检查代码安全漏洞",
        },
      },
      msg(3, "assistant", "turn 1 finished"),
      msg(4, "user", "turn 2: ordinary message"),
      msg(5, "assistant", "no subagents here"),
    ];

    seed(multiTurn, false);
    await renderStrip();

    // The subagent pill survives cross-turn in completed state
    expect(pill("子代理").textContent).toContain("1/1");
    expect(container.querySelector(".animate-ping")).toBeNull();

    await click(pill("子代理"));
    const panel = container.querySelector("[data-testid='run-status-subagents']")?.textContent;
    expect(panel).toContain("code-reviewer");
    expect(panel).toContain("检查代码安全漏洞");
    expect(panel).toContain("已完成");
  });

  it("correctly maps TaskCreate and subsequent TaskUpdate by taskId to complete status", async () => {
    const taskTurn: Message[] = [
      msg(1, "user", "create and complete task"),
      {
        seq: 2,
        role: "tool",
        text: "TaskCreate",
        ts: null,
        args: {
          subject: "在输入框上方模块增加子代理任务信息与呼吸灯",
        },
        result: "Task #13 created successfully",
        todos: {
          replace: false,
          items: [
            {
              id: "13",
              content: "在输入框上方模块增加子代理任务信息与呼吸灯",
              status: "pending",
            },
          ],
        },
      },
      {
        seq: 3,
        role: "tool",
        text: "TaskUpdate",
        ts: null,
        args: {
          taskId: "13",
          status: "completed",
        },
        todos: {
          replace: false,
          items: [
            {
              id: "13",
              content: "",
              status: "complete",
            },
          ],
        },
      },
    ];

    seed(taskTurn, false);
    await renderStrip();

    expect(pill("任务").textContent).toContain("1/1");
    await click(pill("任务"));
    const panel = container.querySelector("[data-testid='run-status-todos']")?.textContent;
    expect(panel).toContain("在输入框上方模块增加子代理任务信息与呼吸灯");
    expect(panel).toContain("已完成");
    expect(panel).not.toContain("待处理");
  });

  it("turns off breathing dots on both 任务 and 子代理 pills when streaming is false", async () => {
    const messages: Message[] = [
      msg(1, "user", "run tasks"),
      {
        seq: 2,
        role: "tool",
        text: "task · Dispatching 4 agents",
        ts: null,
        args: {
          tasks: [
            { name: "A", task: "Task A" },
            { name: "B", task: "Task B" },
            { name: "C", task: "Task C" },
            { name: "D", task: "Task D" },
          ],
        },
      },
      {
        seq: 3,
        role: "tool",
        text: "hub · Waiting for agents",
        ts: null,
        args: { op: "wait" },
        result: {
          details: {
            jobs: [
              { id: "A", status: "completed" },
              { id: "B", status: "completed" },
              { id: "C", status: "completed" },
              { id: "D", status: "running" },
            ],
          },
        },
      },
      todoMsg(4, {
        replace: true,
        items: [{ content: "单一任务", status: "active" }],
      }),
      msg(5, "assistant", "Turn finished."),
    ];

    // While streaming: both pills show breathing light
    seed(messages, true);
    await renderStrip();
    expect(pill("任务").textContent).toContain("0/1");
    expect(pill("子代理").textContent).toContain("3/4");
    expect(container.querySelectorAll(".animate-ping").length).toBeGreaterThanOrEqual(2);

    // When turn ends (streaming: false): breathing lights MUST turn off.
    // (animate-ping is gated on `streaming`, not on per-agent state, so it
    // correctly turns off the instant the host stops speaking.)
    await act(async () => seed(messages, false));
    expect(pill("任务").textContent).toContain("0/1");
    // Subagent D was explicitly reported as "running" by the hub snapshot.
    // Settling the parent turn must NOT promote it to complete — it stays
    // 3/4 until the hub reports a real completion. (Without this fix the
    // pill would show 4/4 with the green tick the moment streaming flipped.)
    expect(pill("子代理").textContent).toContain("3/4");
    expect(container.querySelector(".animate-ping")).toBeNull();

    // Inside panel: when not live, active item displays 待处理 instead of 运行中
    await click(pill("任务"));
    const todoPanel = container.querySelector("[data-testid='run-status-todos']")?.textContent;
    expect(todoPanel).toContain("待处理");
    expect(todoPanel).not.toContain("运行中");
  });

  it("reads completed todo snapshot from message.result without pre-set message.todos", async () => {
    const messages: Message[] = [
      msg(1, "user", "complete todo"),
      {
        seq: 2,
        role: "tool",
        text: "todo",
        ts: null,
        args: { op: "init" },
        result: {
          details: {
            phases: [
              {
                name: "phase1",
                tasks: [{ content: "修复状态问题", status: "completed" }],
              },
            ],
          },
        },
      },
      msg(3, "assistant", "done"),
    ];

    seed(messages, false);
    await renderStrip();
    expect(pill("任务").textContent).toContain("1/1");
    expect(container.querySelector(".animate-ping")).toBeNull();
  });

  it("drills down into task detail and execution status on click, and returns on back", async () => {
    const messages: Message[] = [
      msg(1, "user", "create task"),
      {
        seq: 2,
        role: "tool",
        text: "todo",
        ts: null,
        args: { op: "init" },
        result: {
          details: {
            phases: [
              {
                name: "Diagnose",
                tasks: [
                  {
                    content: "定位页面查询零条数原因",
                    status: "completed",
                    detail: "排查数据库连接池与实体映射",
                  },
                ],
              },
            ],
          },
        },
      },
      msg(3, "assistant", "done"),
    ];

    seed(messages, false);
    await renderStrip();
    await click(pill("任务"));

    // Find the task row button and click it to drill down
    const row = container.querySelector<HTMLButtonElement>("[data-todo-item-key]")!;
    expect(row).not.toBeNull();
    expect(row.textContent).toContain("定位页面查询零条数原因");
    await click(row);

    // Overlay is open
    const overlay = container.querySelector("[data-testid='todo-detail-overlay']");
    expect(overlay).not.toBeNull();
    expect(overlay?.textContent).toContain("定位页面查询零条数原因");
    expect(overlay?.textContent).toContain("Diagnose");
    expect(overlay?.textContent).toContain("已完成");
    expect(overlay?.textContent).toContain("排查数据库连接池与实体映射");

    // Focus moved to back button
    const back = container.querySelector<HTMLButtonElement>("[aria-label='返回任务列表']");
    expect(document.activeElement).toBe(back);

    // Click back to return to the task list
    await click(back!);
    expect(container.querySelector("[data-testid='todo-detail-overlay']")).toBeNull();
    expect(container.querySelectorAll("[data-todo-item-key]")).toHaveLength(1);
    expect(document.activeElement?.getAttribute("data-todo-item-key")).toBe("定位页面查询零条数原因");
  });
});

describe("RunStatusStrip session switch", () => {
  it("clears the popup on the first commit even when both sessions use the same step key", async () => {
    const session = (description: string) => ({
      ...EMPTY_SESSION,
      messages: [msg(1, "user", "inspect"), { ...msg(2, "tool", "Agent"), args: { description } }],
    });
    useChatStore.setState({ bySession: { A: session("Alpha"), B: session("Beta") } });
    const selection = vi.fn(() => container.querySelector('[role="tab"]')?.getAttribute("aria-selected"));
    const render = async (key: string) => {
      await act(async () => root.render(
        <Profiler id="strip" onRender={selection}>
          <RunStatusStrip sessionKey={key} engine="claude" workspacePath={WS} />
        </Profiler>,
      ));
    };
    await render("A");
    await click(pill("子代理"));
    await click(container.querySelector('[data-agent-step-key="2"]')!);
    expect(container.querySelector('[data-testid="subagent-detail-overlay"]')?.textContent).toContain("Alpha");

    selection.mockClear();
    await render("B");
    expect(selection).toHaveNthReturnedWith(1, "false");
    expect(container.querySelector('[data-testid="run-status-subagents"]')).toBeNull();
    await click(pill("子代理"));
    expect(container.querySelector('[data-testid="subagent-detail-overlay"]')).toBeNull();
    expect(container.querySelector('[data-agent-step-key="2"]')?.textContent).toContain("Beta");

    await click(container.querySelector("[aria-label='收起运行状态']")!);
    await render("A");
    expect(container.querySelector("[aria-label='展开运行状态']")).not.toBeNull();
  });

  it("never shows the previous session's summary after a switch", async () => {
    const edited = [msg(1, "user", "a"), msg(2, "tool", "edit_file", "/ws/src/a.ts")];
    useChatStore.setState({
      bySession: {
        A: { messages: edited, streaming: true } as never,
        B: { messages: [msg(1, "user", "b")], streaming: false } as never,
      },
    });
    await act(async () => {
      root.render(<RunStatusStrip sessionKey="A" engine="pi" workspacePath={WS} />);
    });
    // A new tool row in A publishes on the leading edge and opens a window.
    await act(async () => {
      useChatStore.setState((s) => ({
        bySession: {
          ...s.bySession,
          A: {
            messages: [...edited, msg(3, "tool", "edit_file", "/ws/src/b.ts")],
            streaming: true,
          } as never,
        },
      }));
    });
    expect(container.querySelector('[data-testid="run-status-strip"]')).not.toBeNull();

    // Session B has nothing to summarize: the strip is gone in the same render.
    await act(async () => {
      root.render(<RunStatusStrip sessionKey="B" engine="pi" workspacePath={WS} />);
    });
    expect(container.querySelector('[data-testid="run-status-strip"]')).toBeNull();
  });

  it("keeps git refresh on TTL across tab switches and force-refreshes only when a turn settles", async () => {
    const refresh = vi.fn(async () => {});
    useGitStore.setState({ refresh });
    useChatStore.setState({
      bySession: {
        A: {
          messages: [msg(1, "user", "a"), msg(2, "tool", "edit_file", "/ws/src/a.ts")],
          streaming: false,
        } as never,
        B: {
          messages: [
            msg(1, "user", "b"),
            msg(2, "tool", "edit_file", "/ws/src/a.ts"),
            msg(3, "tool", "edit_file", "/ws/src/b.ts"),
          ],
          streaming: false,
        } as never,
      },
    });

    await act(async () => {
      root.render(<RunStatusStrip sessionKey="A" engine="pi" workspacePath={WS} />);
    });
    expect(refresh).toHaveBeenCalledWith(WS, false);
    refresh.mockClear();

    // Switching to another settled session in the same workspace with a
    // different edited file count must not bypass the 30s TTL.
    await act(async () => {
      root.render(<RunStatusStrip sessionKey="B" engine="pi" workspacePath={WS} />);
    });
    expect(refresh).toHaveBeenCalledWith(WS, false);
    refresh.mockClear();

    // A running turn in B settling (streaming: true -> false) force-refreshes.
    await act(async () => {
      useChatStore.setState((s) => ({
        bySession: { ...s.bySession, B: { ...s.bySession.B, streaming: true } },
      }));
    });
    refresh.mockClear();
    await act(async () => {
      useChatStore.setState((s) => ({
        bySession: { ...s.bySession, B: { ...s.bySession.B, streaming: false } },
      }));
    });
    expect(refresh).toHaveBeenCalledWith(WS, true);
  });
});

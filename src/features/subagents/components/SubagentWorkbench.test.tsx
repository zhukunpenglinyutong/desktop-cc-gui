import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { useMissionStore, resetMissionStore } from "@/features/mission/store";
import { resetSubagentWorkbenchStore, useSubagentWorkbenchStore } from "../store";
import { laneStepId, type SubagentLane } from "../overview";
import type { AgentTaskStep, SessionRunGraph } from "@/features/chat/components/agent-task-steps";

declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const focusTab = vi.fn();
const mockChatState = {
  focusTab,
  bySession: {
    "claude/sess-1": { streaming: false },
    "new:claude:/repo": { streaming: false },
  },
};
vi.mock("@/features/chat/store", () => ({
  useChatStore: Object.assign((selector: (s: { focusTab: typeof focusTab }) => unknown) =>
    selector(mockChatState),
  { getState: () => mockChatState }),
}));

function graphWithAgents(subagents: AgentTaskStep[]): SessionRunGraph {
  return {
    mode: "multi-agent",
    mainSteps: [],
    phases: [],
    subagents,
    backgroundTasks: [],
    persistentTasks: [],
    activeCount: 0,
    completedCount: subagents.length,
    activeItem: null,
  };
}

const scout: AgentTaskStep = { key: "1", label: "审查 auth.ts", state: "complete" };
const LANE: SubagentLane = {
  key: "claude/sess-1/repo",
  engine: "claude",
  sessionId: "sess-1",
  workspacePath: "/repo",
  title: "重构登录模块",
  streaming: false,
  steps: [scout],
  graph: graphWithAgents([scout]),
};
let lanes: SubagentLane[] = [LANE];
const useLanes = vi.fn(() => lanes);
vi.mock("../use-subagent-lanes", () => ({
  useSubagentLanes: useLanes,
}));

// 延迟到 mock 就位后再导入，确保组件拿到的是上面两个 mock。
const { SubagentWorkbench } = await import("./SubagentWorkbench");

let container: HTMLDivElement;
let root: Root;

function mount(): void {
  act(() => {
    root.render(<SubagentWorkbench />);
  });
}

function clickText(text: string): void {
  const button = [...document.body.querySelectorAll("button")].find((candidate) =>
    candidate.textContent?.includes(text),
  );
  if (!button) throw new Error(`button not found: ${text}`);
  act(() => {
    button.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
  });
}

beforeEach(() => {
  lanes = [LANE];
  focusTab.mockClear();
  useLanes.mockClear();
  resetMissionStore();
  resetSubagentWorkbenchStore();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("SubagentWorkbench 打开对话", () => {
  it("点击「打开对话」让其他中心面让位，并跳到该会话（issue 1 回归）", () => {
    // 维护者复现：openSession 只调了 focusTab，没调 dismissCenterSurfaces，
    // 工作台自己的 active 不会被清掉，画面不会让位给对话。
    useMissionStore.setState({ open: true, active: true });
    mount();

    clickText("重构登录模块");
    expect(focusTab).toHaveBeenCalledWith("claude", "sess-1", "/repo");
    expect(useMissionStore.getState().active).toBe(false);
    expect(useSubagentWorkbenchStore.getState().active).toBe(false);
  });

  it("待发会话（sessionId 为 null）也能打开，不被过滤掉", () => {
    // 维护者指出 `if (lane.sessionId)` 判断应去掉——focusTab 本就支持
    // sessionId === null 的待发页签。
    lanes = [{ ...LANE, sessionId: null }];
    useMissionStore.setState({ open: true, active: true });
    mount();

    clickText("重构登录模块");
    expect(focusTab).toHaveBeenCalledWith("claude", null, "/repo");
  });
});

it("按会话和步骤共同定位，选中已打开工作台中的正确泳道", () => {
  const verifier: AgentTaskStep = {
    key: "1", label: "验证修复", state: "complete", detail: "检查回归", result: "验证通过",
  };
  const target: SubagentLane = {
    ...LANE,
    key: "claude/sess-2",
    sessionId: "sess-2",
    steps: [verifier],
    graph: graphWithAgents([verifier]),
  };
  lanes = [LANE, target];
  useSubagentWorkbenchStore.getState().openWorkbench();
  mount();

  act(() => useSubagentWorkbenchStore.getState().openWorkbench(laneStepId(target.key, "1")));

  const selected = container.querySelectorAll('[aria-pressed="true"]');
  expect(selected).toHaveLength(1);
  expect(selected[0].textContent).toContain("验证修复");
  const details = container.querySelectorAll("aside");
  expect(details).toHaveLength(1);
  expect(details[0].dataset.testid).toBe("swimlane-node-detail");
  expect(details[0].querySelector('section p')?.textContent).toBe("检查回归");
  expect(details[0].textContent).toContain("验证通过");
});

it("only reads lanes while the workbench surface is visible", () => {
  const show = (visible: boolean) => act(() => root.render(<SubagentWorkbench visible={visible} />));
  show(false);
  expect(useLanes).not.toHaveBeenCalled();
  show(true);
  expect(useLanes).toHaveBeenCalledTimes(1);
  show(false);
  act(() => useSubagentWorkbenchStore.getState().select(laneStepId(LANE.key, "1")));
  expect(useLanes).toHaveBeenCalledTimes(1);
  show(true);
  expect(useLanes).toHaveBeenCalledTimes(2);
  expect(container.querySelector('[data-swimlane-node][aria-pressed="true"]')?.textContent).toContain("审查 auth.ts");
});

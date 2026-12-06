import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { useMissionStore, resetMissionStore } from "@/features/mission/store";
import { resetSubagentWorkbenchStore, useSubagentWorkbenchStore } from "../store";
import type { SubagentLane } from "../overview";

declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const focusTab = vi.fn();
vi.mock("@/features/chat/store", () => ({
  useChatStore: Object.assign((selector: (s: { focusTab: typeof focusTab }) => unknown) =>
    selector({ focusTab }),
  { getState: () => ({ focusTab }) }),
}));

const LANE: SubagentLane = {
  key: "claude/sess-1/repo",
  engine: "claude",
  sessionId: "sess-1",
  workspacePath: "/repo",
  title: "重构登录模块",
  streaming: false,
  steps: [{ key: "1", label: "审查 auth.ts", state: "complete" }],
};
let lanes: SubagentLane[] = [LANE];
vi.mock("../use-subagent-lanes", () => ({
  useSubagentLanes: () => lanes,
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

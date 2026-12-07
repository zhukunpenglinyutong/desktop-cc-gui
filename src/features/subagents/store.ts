import { create } from "zustand";

/** 中心页签 key 前缀；use-chat-tabs 按它路由 select/close。 */
export const SUBAGENTS_TAB_PREFIX = "subagents:";
export const SUBAGENTS_WORKBENCH_TAB_KEY = SUBAGENTS_TAB_PREFIX + "workbench";
export const OPEN_SWIMLANE_PANEL_EVENT = "ccgui:open-swimlane-panel";

export function requestOpenSwimlanePanel(selectedKey?: string): void {
  if (selectedKey) useSubagentWorkbenchStore.getState().select(selectedKey);
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(OPEN_SWIMLANE_PANEL_EVENT, { detail: { selectedKey } }));
  }
}

interface SubagentWorkbenchState {
  /** 中心页签是否打开。 */
  open: boolean;
  /** 工作台是否为当前中心页签。 */
  active: boolean;
  /** 选中的泳道项 key（`${sessionKey}::${stepKey}`），用于详情面板。 */
  selectedKey: string | null;
  /** 打开（或聚焦）工作台中心页签。 */
  openWorkbench: (selectedKey?: string) => void;
  activate: () => void;
  deactivate: () => void;
  close: () => void;
  select: (key: string | null) => void;
}

/**
 * 子智能体工作台的页签开关状态。
 *
 * 展示的数据本身不在这个 store 里——它直接从聊天 store 的
 * `openTabs` + `bySession`（`subagentHistory`/`messages`）实时派生
 * （见 `overview.ts` 的 `buildSubagentLanes`），不做历史扫描、不落盘：
 * 只有当前仍打开的会话里正在/曾经发生过子智能体调用时才会出现在泳道里。
 */
export const useSubagentWorkbenchStore = create<SubagentWorkbenchState>()((set, get) => ({
  open: false,
  active: false,
  selectedKey: null,

  openWorkbench: (selectedKey) => set((state) => ({
    open: true,
    active: true,
    selectedKey: selectedKey ?? state.selectedKey,
  })),
  activate: () => set({ active: true }),
  deactivate: () => {
    if (!get().active) return;
    set({ active: false });
  },
  close: () => set({ open: false, active: false, selectedKey: null }),
  select: (selectedKey) => set({ selectedKey }),
}));

/** 重置到初始状态（测试用）。 */
export function resetSubagentWorkbenchStore(): void {
  useSubagentWorkbenchStore.setState({
    open: false,
    active: false,
    selectedKey: null,
  });
}

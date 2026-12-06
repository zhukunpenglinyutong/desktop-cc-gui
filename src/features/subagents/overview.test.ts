import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import type { ActiveSession } from "@/features/chat/store/persistence";
import type { SessionState } from "@/features/chat/store/stream";
import {
  baseName,
  buildSubagentLanes,
  laneStepId,
  resolveSelection,
} from "./overview";

function tool(seq: number, text: string, args?: unknown, result?: unknown): Message {
  return { seq, role: "tool", text, ts: null, args, result } as Message;
}

function session(overrides: Partial<SessionState> = {}): SessionState {
  return {
    messages: [],
    subagentHistory: [],
    nextBefore: null,
    loading: false,
    streaming: false,
    turnStartedAt: null,
    ...overrides,
  } as SessionState;
}

const TAB_A: ActiveSession = { engine: "omp", sessionId: "s1", workspacePath: "/ws/alpha" };
const TAB_B: ActiveSession = { engine: "claude", sessionId: "s2", workspacePath: "/ws/beta" };

const DISPATCH = tool(2, "task · Dispatching parallel agents", {
  tasks: [
    { agent: "task", name: "ReviewPR", task: "审查这次改动" },
    { agent: "task", name: "RunTests", task: "跑一遍测试" },
  ],
});

describe("buildSubagentLanes", () => {
  it("只收集真的派生过子智能体的已打开会话，空闲会话不出现在泳道里", () => {
    const bySession: Record<string, SessionState> = {
      [`${TAB_A.engine}/${TAB_A.sessionId}`]: session({ messages: [DISPATCH], streaming: true }),
      [`${TAB_B.engine}/${TAB_B.sessionId}`]: session({ messages: [] }), // 没有子智能体
    };
    const lanes = buildSubagentLanes([TAB_A, TAB_B], bySession);
    expect(lanes).toHaveLength(1);
    expect(lanes[0].key).toBe("omp/s1");
    expect(lanes[0].steps.map((s) => s.label)).toEqual(["ReviewPR", "RunTests"]);
    expect(lanes[0].streaming).toBe(true);
  });

  it("传入会话标题表后，泳道带上 customTitle || title（issue 6 回归：同项目多对话时分得清）", () => {
    const bySession: Record<string, SessionState> = {
      [`${TAB_A.engine}/${TAB_A.sessionId}`]: session({ messages: [DISPATCH] }),
    };
    const lanes = buildSubagentLanes([TAB_A], bySession, {
      [`${TAB_A.engine}/${TAB_A.sessionId}`]: "修复登录重定向",
    });
    expect(lanes[0].title).toBe("修复登录重定向");
  });

  it("没有对应标题时 title 留空，由界面自己退回「新对话」", () => {
    const bySession: Record<string, SessionState> = {
      [`${TAB_A.engine}/${TAB_A.sessionId}`]: session({ messages: [DISPATCH] }),
    };
    const lanes = buildSubagentLanes([TAB_A], bySession, {});
    expect(lanes[0].title).toBeUndefined();
  });

  it("关闭的标签页（不在 openTabs 里）不会出现在泳道中——这是实时检测而非历史扫描", () => {
    // bySession 里仍留着一条旧记录（例如刚关闭的瞬间），但 openTabs 已经不含它。
    const bySession: Record<string, SessionState> = {
      [`${TAB_A.engine}/${TAB_A.sessionId}`]: session({ messages: [DISPATCH] }),
    };
    expect(buildSubagentLanes([], bySession)).toHaveLength(0);
  });

  it("subagentHistory 里的旧一轮子智能体记录也会被合并进来", () => {
    const bySession: Record<string, SessionState> = {
      [`${TAB_A.engine}/${TAB_A.sessionId}`]: session({
        messages: [],
        subagentHistory: [DISPATCH],
      }),
    };
    const lanes = buildSubagentLanes([TAB_A], bySession);
    expect(lanes).toHaveLength(1);
    expect(lanes[0].steps).toHaveLength(2);
  });
});

describe("laneStepId / resolveSelection", () => {
  it("能从拼接的 selection key 里还原出原来的泳道与子智能体步骤", () => {
    const bySession: Record<string, SessionState> = {
      [`${TAB_A.engine}/${TAB_A.sessionId}`]: session({ messages: [DISPATCH] }),
    };
    const lanes = buildSubagentLanes([TAB_A], bySession);
    const step = lanes[0].steps[0];
    const id = laneStepId(lanes[0].key, step.key);
    const resolved = resolveSelection(lanes, id);
    expect(resolved?.lane.key).toBe(lanes[0].key);
    expect(resolved?.step.key).toBe(step.key);
  });

  it("会话关闭、泳道消失后，旧的 selection key 解析不出任何东西", () => {
    expect(resolveSelection([], "omp/s1::2:ReviewPR")).toBeUndefined();
    expect(resolveSelection([], null)).toBeUndefined();
  });
});

describe("baseName", () => {
  it("同时支持正斜杠与反斜杠路径", () => {
    expect(baseName("/ws/alpha/project")).toBe("project");
    expect(baseName("B:\\zhumian\\zm\\cc gui\\desktop-cc-gui")).toBe("desktop-cc-gui");
    expect(baseName("/ws/alpha/project/")).toBe("project");
  });
});

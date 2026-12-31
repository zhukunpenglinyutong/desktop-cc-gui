import { expect, it, vi } from "vitest";
import { runMissionAgentPrompt } from "@/features/mission/agent-bridge";
import { parseAgentKeyValues } from "@/features/mission/engine/native";
import type { EngineEventPayload } from "./events";
import { ipc } from "./ipc";

let dispatch: (events: EngineEventPayload[]) => void;
vi.mock("@/lib/events", () => ({
  listenMissionAgentEvents: async (onEvents: typeof dispatch) => {
    dispatch = onEvents;
    return () => {};
  },
}));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    missionAgentStart: vi.fn(async ({ runId }: { runId: string }) => ({ runId, sessionId: null })),
    missionAgentInterrupt: vi.fn(async () => true),
  },
}));

it.each([
  { last: "", risk: "high" },
  { last: "risk=low", risk: "low" },
])("uses the latest mission result with a body when the last item is '$last'", async ({ last, risk }) => {
  const run = runMissionAgentPrompt({ engine: "codex", workspacePath: "/ws", prompt: "检查风险" });
  const { runId } = vi.mocked(ipc.missionAgentStart).mock.calls.at(-1)![0];
  const event = { runId, engine: "codex", sessionId: null };
  const memoryCitation = { entries: [{ path: "MEMORY.md", lineStart: 2, lineEnd: 4, note: "来源" }], threadIds: [] };
  dispatch([
    { ...event, seq: 1, kind: "message", data: { role: "assistant", text: "risk=high" } },
    { ...event, seq: 2, kind: "message", data: { role: "assistant", text: last, memoryCitation } },
    { ...event, seq: 3, kind: "done", data: { usage: null } },
  ]);
  const { text } = await run.promise;
  expect(parseAgentKeyValues(text)).toEqual({ text: "risk=" + risk, risk });
});

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";

let eventHandler: ((events: EngineEventPayload[]) => void) | null = null;

vi.mock("@/lib/events", () => ({
  listenMissionAgentEvents: vi.fn((cb: (events: EngineEventPayload[]) => void) => {
    eventHandler = cb;
    return Promise.resolve(() => {});
  }),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    missionAgentStart: vi.fn(),
    missionAgentInterrupt: vi.fn().mockResolvedValue(undefined),
    answerQuestion: vi.fn().mockResolvedValue(undefined),
  },
}));

import { ipc } from "@/lib/ipc";
import { runMissionAgentPrompt } from "./agent-bridge";

describe("runMissionAgentPrompt interactive approval guard", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("cancels and fails immediately when a permission question arrives instead of timing out at 600s", async () => {
    vi.mocked(ipc.missionAgentStart).mockImplementation(async (args) => ({
      runId: args.runId,
      sessionId: "sid-bg",
    }));

    const run = runMissionAgentPrompt({
      engine: "agy",
      workspacePath: "/tmp/ws",
      prompt: "run background task",
    });

    // Wait for missionAgentStart promise resolution.
    await vi.advanceTimersByTimeAsync(0);
    const startedRunId = vi.mocked(ipc.missionAgentStart).mock.calls[0][0].runId;
    expect(eventHandler).toBeTruthy();

    // Deliver a permission approval request into the mission stream.
    eventHandler!([
      {
        runId: startedRunId,
        sessionId: "sid-bg",
        engine: "agy",
        seq: 1,
        kind: "question",
        data: {
          requestId: "perm-99",
          input: {
            questions: [
              {
                question: "Run shell command",
                header: "Antigravity",
                options: [{ value: "allow_once", label: "Allow" }],
              },
            ],
          },
        },
      },
    ]);

    await expect(run.promise).rejects.toThrow(/Run shell command/);
    // Must explicitly cancel (null), never auto-approve, and interrupt the run immediately.
    expect(ipc.answerQuestion).toHaveBeenCalledWith(startedRunId, "perm-99", null);
    expect(ipc.missionAgentInterrupt).toHaveBeenCalledWith(startedRunId);
  });
});

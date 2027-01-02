import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { runMissionAgentPrompt } from "./agent-bridge";

vi.mock("@/lib/ipc", () => ({
  ipc: { missionAgentStart: vi.fn(), missionAgentInterrupt: vi.fn(async () => true) },
}));
vi.mock("@/lib/events", () => ({
  listenMissionAgentEvents: vi.fn(async () => () => {}),
}));

type Started = Awaited<ReturnType<typeof ipc.missionAgentStart>>;

const OPTIONS = { engine: "claude", workspacePath: "/w1", prompt: "review" };

/** The backend may still be looking for the CLI when a node is stopped. */
describe("stopping a mission agent before it has started", () => {
  let launch: PromiseWithResolvers<Started>;

  beforeEach(() => {
    vi.clearAllMocks();
    launch = Promise.withResolvers<Started>();
    vi.mocked(ipc.missionAgentStart).mockReturnValueOnce(launch.promise);
  });

  const startedRunId = () => vi.mocked(ipc.missionAgentStart).mock.calls[0]![0].runId;

  it("an abort interrupts the pending launch by the id it was started with", async () => {
    const abort = new AbortController();
    const run = runMissionAgentPrompt({ ...OPTIONS, signal: abort.signal });
    abort.abort();
    await expect(run.promise).rejects.toThrow("cancelled");
    expect(ipc.missionAgentInterrupt).toHaveBeenCalledWith(startedRunId());
    launch.reject(new Error("CCGUI_SEND_CANCELLED"));
  });

  it("interrupt() ends the run once the backend gives up the launch", async () => {
    const run = runMissionAgentPrompt(OPTIONS);
    run.interrupt();
    expect(ipc.missionAgentInterrupt).toHaveBeenCalledWith(startedRunId());
    launch.reject(new Error("CCGUI_SEND_CANCELLED"));
    await expect(run.promise).rejects.toThrow("CCGUI_SEND_CANCELLED");
  });
});

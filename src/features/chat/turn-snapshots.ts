import { ipc } from "@/lib/ipc";
import { sha256Hex } from "@/lib/sha256";

const inFlight = new Map<string, Promise<void>>();
const turns = new Map<string, { engine: string; workspacePath: string; userTextSha256: string; snapshotId: string }>();

export function waitForTurnSnapshot(engine: string, sessionId: string) {
  return inFlight.get(`${engine}/${sessionId}`);
}

export async function captureBeforeTurn(
  engine: string,
  sessionId: string | null,
  workspacePath: string,
  promptText: string,
  runId: string,
): Promise<void> {
  const userTextSha256 = sha256Hex(promptText);
  if (sessionId) await waitForTurnSnapshot(engine, sessionId);
  turns.set(runId, { engine, workspacePath, userTextSha256, snapshotId: runId });
  try {
    await ipc.captureTurnSnapshot?.(engine, sessionId, workspacePath, { userTextSha256 }, "before", runId);
  } catch {
    // A missing snapshot affects file restoration only.
  }
}

export function discardTurnSnapshot(runId: string): void {
  turns.delete(runId);
}

export function bindTurnSnapshot(requestedRunId: string, actualRunId: string): void {
  if (requestedRunId === actualRunId) return;
  const turn = turns.get(requestedRunId);
  if (!turn) return;
  turns.delete(requestedRunId);
  turns.set(actualRunId, turn);
}

export function captureAfterTurn(runId: string, sessionId: string | null): void {
  const turn = turns.get(runId);
  discardTurnSnapshot(runId);
  if (!turn || !sessionId) return;
  const { engine, workspacePath, userTextSha256, snapshotId } = turn;
  const key = `${engine}/${sessionId}`;
  const task = (async () => {
    try {
      await ipc.captureTurnSnapshot?.(engine, sessionId, workspacePath, { userTextSha256 }, "after", snapshotId);
    } catch {
      // Restore reports the missing snapshot if the user requests it.
    }
  })();
  inFlight.set(key, task);
  void task.then(() => {
    if (inFlight.get(key) === task) inFlight.delete(key);
  });
}

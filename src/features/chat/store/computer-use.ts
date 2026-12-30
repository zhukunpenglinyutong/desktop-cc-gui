import { ipc } from "@/lib/ipc";
import { runLifecycles } from "./engine-lifecycle";
import { runRouting, type BySessionSlice, type SessionState } from "./stream";

/** An observed turn must never inherit the local send's shortcut. */
export function ownsComputerUse(session: SessionState | undefined, runId: string): boolean {
  // The lifecycle is keyed by the actual launch id (including legacy ACK
  // rekeys), whereas the session can disappear or be reused mid-turn.
  const launch = runLifecycles.get(runId);
  if (launch?.computerUse != null) return launch.computerUse;
  return !!session?.activeComputerUse && session.streaming && session.observedTurn == null &&
    (!session.computerUseRunId || session.computerUseRunId === runId);
}

/** Resolve by run, including background or closed tabs, never by selection. */
export function computerUseRuns(state: BySessionSlice): string[] {
  const owners: string[] = [];
  for (const [id, key] of runRouting) {
    if (ownsComputerUse(state.bySession[key], id)) owners.push(id);
  }
  return owners;
}

export function setComputerUseShortcut(active: boolean) {
  void ipc.computerUseSetActive?.(active)?.catch(() => {
    console.warn("Could not update the computer-use Escape shortcut", { active });
  });
}

export function releaseComputerUseIfIdle(state: BySessionSlice, endingId?: string) {
  if (!computerUseRuns(state).some(id => id !== endingId)) setComputerUseShortcut(false);
}

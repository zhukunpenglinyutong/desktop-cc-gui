import { ipc } from "@/lib/ipc";
import { runRouting, type BySessionSlice, type SessionState } from "./stream";

/** activeComputerUse also remembers the last prompt for retry. An observed
 * turn in that session must never inherit the local send's shortcut. */
export function ownsComputerUse(session: SessionState | undefined, runId: string): boolean {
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

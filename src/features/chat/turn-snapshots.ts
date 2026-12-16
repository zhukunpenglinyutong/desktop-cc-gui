import { ipc, type TurnAnchor, type TurnFilesPreview } from "@/lib/ipc";

/** Snapshot capture happens in the host's tool dispatch. The renderer only
 * requests a list to confirm and sends back the paths the user approved. */
export async function inspectTurnFiles(
  engine: string,
  sessionId: string,
  workspacePath: string,
  anchor: TurnAnchor,
): Promise<TurnFilesPreview> {
  try {
    return await ipc.previewTurnFiles(engine, sessionId, workspacePath, anchor);
  } catch {
    return { available: false, files: [], conflicts: [], incomplete: true, otherRunning: false };
  }
}

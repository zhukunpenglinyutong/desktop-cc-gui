import type { TFunction } from "i18next";
import { ipc, type SessionMeta } from "@/lib/ipc";

/** Engine + session ID alone cannot distinguish a local transcript from
 * an external row that was replaced while confirmation was open. */
export function sameSessionTarget(row: SessionMeta, target: SessionMeta) {
  return row.engine === target.engine &&
    row.sessionId === target.sessionId &&
    row.workspacePath === target.workspacePath &&
    row.filePath === target.filePath &&
    !!row.remote === !!target.remote &&
    row.remotePath === target.remotePath;
}

export async function deleteSessionHistory(session: SessionMeta, t: TFunction) {
  const { engine, sessionId, workspacePath, remotePath } = session;
  if (!session.remote) {
    if (engine === "opencode") {
      return ipc.deleteSession(engine, sessionId, { workspacePath, filePath: session.filePath });
    }
    return ipc.deleteSession(engine, sessionId);
  }
  // A plugin may provide only a summary. A missing remote path never
  // authorizes deleting a local session with the same engine and ID.
  if (!remotePath?.trim()) throw new Error(t("chat.remoteSessionDeletePathMissing"));
  return ipc.deleteRemoteSession(workspacePath, engine, sessionId, remotePath);
}

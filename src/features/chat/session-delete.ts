import { ipc, type SessionMeta } from "@/lib/ipc";
import { listExternalSessionMetas } from "@/features/plugins/runtime/session-source";

export const REMOTE_SESSION_PATH_UNAVAILABLE =
  "CCGUI_REMOTE_SESSION_PATH_UNAVAILABLE";

export function sameSessionIdentity(
  left: Pick<SessionMeta, "engine" | "sessionId" | "workspacePath">,
  right: Pick<SessionMeta, "engine" | "sessionId" | "workspacePath">,
): boolean {
  return (
    left.engine === right.engine &&
    left.sessionId === right.sessionId &&
    left.workspacePath === right.workspacePath
  );
}

export type RemoteDeleteTarget = Pick<
  SessionMeta,
  "engine" | "sessionId" | "workspacePath" | "remote" | "remotePath"
>;

/** A remote row may appear from the launch event before its plugin source has
 * supplied remotePath. Ask the current session sources for that exact
 * identity, but never reinterpret the missing path as permission to delete a
 * local session with the same engine/id. */
export async function resolveRemoteDeletePath(
  session: RemoteDeleteTarget,
): Promise<string> {
  if (session.remotePath) return session.remotePath;
  const refreshed = (await listExternalSessionMetas()).find(
    (candidate) =>
      candidate.remote &&
      Boolean(candidate.remotePath) &&
      sameSessionIdentity(candidate, session),
  );
  if (!refreshed?.remotePath) {
    throw new Error(REMOTE_SESSION_PATH_UNAVAILABLE);
  }
  return refreshed.remotePath;
}

export async function deleteRemoteSessionSource(
  session: RemoteDeleteTarget,
): Promise<void> {
  const remotePath = await resolveRemoteDeletePath(session);
  await ipc.deleteRemoteSession(
    session.workspacePath,
    session.engine,
    session.sessionId,
    remotePath,
  );
}

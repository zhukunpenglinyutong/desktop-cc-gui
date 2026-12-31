import { listenTerminalOutput, type TerminalOutputPayload } from "@/lib/events";
import { ipc, type OpenedTerminal } from "@/lib/ipc";
import { createInputQueue, type TerminalInputQueue } from "./input-queue";

/** A tab survives xterm remounts. Only the matching instance owns its input
 * and output. Keep high-frequency writes outside React state. */
const MAX_BUFFER_CHARS = 200_000;
type Writer = (data: string) => void;
type OpenArgs = Parameters<typeof ipc.terminalOpen>[0];
type Pending = { data: string; terminated: boolean };
interface Session {
  backlog: string;
  writer?: Writer;
  onError?: (message: string | null) => void;
  args?: OpenArgs;
  generation: number;
  restarting: boolean;
  input?: TerminalInputQueue;
  opened?: OpenedTerminal;
  opening?: Promise<OpenedTerminal | null>;
  pending: Map<string, Pending>;
  ended: boolean;
}

const sessions = new Map<string, Session>();
let listening: Promise<void> | undefined;

function sessionFor(id: string): Session {
  let session = sessions.get(id);
  if (!session) {
    session = { backlog: "", pending: new Map(), ended: false, generation: 0, restarting: false };
    sessions.set(id, session);
  }
  return session;
}

export function registerTerminalTab(id: string): void {
  sessionFor(id);
}

export function hasTerminalTab(id: string): boolean {
  return sessions.has(id);
}

function append(buffer: string, data: string): string {
  const next = buffer + data;
  const start = next.length - MAX_BUFFER_CHARS;
  if (start <= 0) return next;
  // Never split a surrogate pair at the scrollback limit.
  const code = next.charCodeAt(start);
  return next.slice(code >= 0xdc00 && code <= 0xdfff ? start + 1 : start);
}

function cancelInput(session: Session) {
  session.input?.cancel();
  session.input = undefined;
}

function endInstance(session: Session) {
  cancelInput(session);
  session.ended = true;
  session.opened = undefined;
}

function deliver(session: Session, { data, terminated }: Pending) {
  if (data) {
    session.backlog = append(session.backlog, data);
    session.writer?.(data);
  }
  if (terminated) endInstance(session);
}

function receive(chunks: TerminalOutputPayload[]) {
  for (const chunk of chunks) {
    const session = sessions.get(chunk.id);
    if (!session) continue; // A late event must never recreate a closed tab.
    if (session.opened?.instanceId === chunk.instanceId) {
      deliver(session, chunk);
    } else if (session.opening) {
      // A short-lived command may exit before the open response arrives.
      // Wait for the real instance ID before replaying anything into xterm.
      const pending = session.pending.get(chunk.instanceId);
      if (pending?.terminated) continue;
      session.pending.set(chunk.instanceId, {
        data: append(pending?.data ?? "", chunk.data),
        terminated: chunk.terminated,
      });
    }
  }
}

export function ensureTerminalOutputListener(): Promise<void> {
  listening ??= listenTerminalOutput(receive).then(
    () => undefined,
    (error: unknown) => {
      listening = undefined;
      throw error;
    },
  );
  return listening;
}

export function terminalBacklog(id: string): string {
  return sessions.get(id)?.backlog ?? "";
}

export function clearTerminalSessionState(id: string): void {
  const session = sessions.get(id);
  if (!session) return;
  endInstance(session);
  session.writer = undefined;
  session.onError = undefined;
  session.pending.clear();
  sessions.delete(id);
}

export function setTerminalWriter(
  id: string,
  writer: Writer | null,
  onError?: Session["onError"],
): void {
  const session = writer ? sessionFor(id) : sessions.get(id);
  if (!session) return;
  session.writer = writer ?? undefined;
  session.onError = writer ? onError : undefined;
}

function markTerminalOpened(session: Session, opened: OpenedTerminal): void {
  // A fresh identity also distinguishes a later open with the same wire ID.
  session.opened = { ...opened };
  session.ended = false;
  const pending = session.pending.get(opened.instanceId);
  session.pending.clear();
  if (pending) deliver(session, pending);
  if (session.opened) session.onError?.(null);
}

export function markTerminalClosed(id: string, instanceId: string): void {
  const session = sessions.get(id);
  if (!session || session.opened?.instanceId !== instanceId) return;
  endInstance(session);
}

export function getOpenedTerminal(id: string): OpenedTerminal | undefined {
  const session = sessions.get(id);
  return session?.restarting ? undefined : session?.opened;
}

export function hasTerminalSession(id: string): boolean {
  return !!getOpenedTerminal(id);
}

/** Share pending IPC across React remounts. Only a user-created new installer
 * tab may reserve a new PTY. A completed installer remains a replay surface. */
export function openTerminalSession(args: OpenArgs): Promise<OpenedTerminal | null> {
  const { id, purpose = "interactive" } = args;
  const session = sessionFor(id);
  // Apply the same purpose check as terminal_open even when no new IPC is
  // needed. An existing interactive PTY cannot become an installer.
  if (session.args && session.args.purpose !== purpose) {
    return Promise.reject(new Error("CLI_TERMINAL_EXITED"));
  }
  if (session.restarting) return Promise.resolve(null);
  session.args = { ...args, purpose };
  if (session.opening) return session.opening;
  if (session.opened) return Promise.resolve(session.opened);
  if (purpose === "installer" && session.ended) return Promise.resolve(null);
  return beginOpen(session, args);
}

function owns(id: string, session: Session, generation: number): boolean {
  return sessions.get(id) === session && session.generation === generation;
}

function beginOpen(session: Session, args: OpenArgs): Promise<OpenedTerminal | null> {
  const { id } = args;
  const { generation, opened: previous } = session;
  session.opening = ensureTerminalOutputListener()
    .then(async () => {
      if (!owns(id, session, generation) || session.opened !== previous) return null;
      const opened = await ipc.terminalOpen(args);
      if (!owns(id, session, generation)) {
        // Close raced the open response. Tab IDs are globally unique and
        // never reused after removal. An in-flight replacement owns its ID.
        if (!sessions.has(id)) await ipc.terminalClose(id);
        return null;
      }
      // terminal_open is idempotent. An EOF received during recovery wins
      // over a delayed reply for that same PTY, including any late bytes.
      if (previous?.instanceId === opened.instanceId && session.opened !== previous) return null;
      markTerminalOpened(session, opened);
      return session.opened ?? null;
    })
    .catch((error: unknown) => {
      if (owns(id, session, generation)) throw error;
      return null;
    })
    .finally(() => {
      session.opening = undefined;
      session.pending.clear();
    });
  return session.opening;
}

/** Retire input before invoking close. Keep receiving A's final output until
 * EOF or the close acknowledgement, but never let an ordinary open join B. */
export async function restartTerminalSession(
  args: OpenArgs, previousInstanceId: string,
): Promise<OpenedTerminal | null> {
  const { id, purpose = "interactive" } = args;
  const session = sessions.get(id);
  if (!session || session.restarting || session.opened?.instanceId !== previousInstanceId) return null;
  if (purpose === "installer" || session.args?.purpose !== purpose) {
    throw new Error("CLI_TERMINAL_EXITED");
  }
  session.restarting = true;
  const generation = ++session.generation;
  // Revoke previously captured launch handles even if close fails and the
  // same physical PTY remains available for a new, explicit attempt.
  session.opened = { ...session.opened };
  cancelInput(session);
  try {
    // If a natural recovery was already in flight, close its result too.
    // terminal_close is keyed by tab ID, so it must precede the next open.
    if (session.opening) await session.opening;
    if (!owns(id, session, generation)) return null;
    await ipc.terminalClose(id);
    if (!owns(id, session, generation)) return null;
    endInstance(session);
    session.args = { ...args, purpose };
    const opened = await beginOpen(session, args);
    return owns(id, session, generation) && session.opened === opened ? opened : null;
  } finally {
    // On close failure the previous instance is eligible for an explicit
    // retry. Its cancelled queue can never become live again.
    session.restarting = false;
  }
}

function inputFor(id: string, instanceId: string): TerminalInputQueue | undefined {
  const session = sessions.get(id);
  if (!session || session.restarting || session.opened?.instanceId !== instanceId) return;
  if (session.input) return session.input;
  const { generation } = session;
  let target = session.opened;
  const current = () => owns(id, session, generation) && session.opened === target;
  const missing = (error: unknown) => String(error).includes("Terminal session not found");
  const queue = createInputQueue({
    write: async (data) => {
      if (current()) await ipc.terminalWrite(id, data, target.instanceId);
    },
    isSessionGone: (error) => current() && session.args?.purpose !== "installer" && missing(error),
    reopen: async () => {
      if (!current() || !session.args) return;
      try {
        // Only a natural, missing-session failure can move this queue to a
        // replacement. EOF, tab removal and intentional restart cancel it.
        const replacement = await beginOpen(session, session.args);
        if (replacement && owns(id, session, generation) && session.input === queue
          && session.opened === replacement) {
          target = replacement;
        } else {
          queue.cancel();
        }
      } catch (error) {
        if (current()) {
          endInstance(session);
          session.onError?.(String(error));
        }
        throw error;
      }
    },
    onError: (error) => {
      if (!current()) return;
      if (missing(error)) endInstance(session);
      session.onError?.(String(error));
    },
  });
  session.input = queue;
  return queue;
}

export function sendTerminalInput(id: string, instanceId: string, data: string): Promise<void> {
  if (sessions.get(id)?.args?.purpose === "installer") data = data.includes("\x03") ? "\x03" : "";
  return inputFor(id, instanceId)?.send(data) ?? Promise.resolve();
}

export async function submitTerminalScript(id: string, opened: OpenedTerminal, data: string): Promise<void> {
  if (sessions.get(id)?.args?.purpose === "installer" || getOpenedTerminal(id) !== opened) return;
  await inputFor(id, opened.instanceId)?.submit(async () => {
    if (getOpenedTerminal(id) === opened) await ipc.terminalWrite(id, data, opened.instanceId);
  });
}

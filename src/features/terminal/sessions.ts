import { listenTerminalOutput, type TerminalOutputPayload } from "@/lib/events";
import { ipc, type OpenedTerminal, type TerminalPurpose } from "@/lib/ipc";

/** A tab survives xterm remounts. Only the matching instance owns its input
 * and output. Keep high-frequency writes outside React state. */
const MAX_BUFFER_CHARS = 200_000;
type Writer = (data: string) => void;
type Pending = { data: string; terminated: boolean };
interface Session {
  backlog: string;
  writer?: Writer;
  opened?: OpenedTerminal;
  opening?: Promise<OpenedTerminal | null>;
  pending: Map<string, Pending>;
  ended: boolean;
  purpose?: TerminalPurpose;
}

const sessions = new Map<string, Session>();
let listening: Promise<void> | undefined;

function sessionFor(id: string): Session {
  let session = sessions.get(id);
  if (!session) {
    session = { backlog: "", pending: new Map(), ended: false };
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

function deliver(session: Session, { data, terminated }: Pending) {
  if (data) {
    session.backlog = append(session.backlog, data);
    session.writer?.(data);
  }
  if (terminated) {
    session.ended = true;
    session.opened = undefined;
  }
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
  sessions.delete(id);
}

export function setTerminalWriter(id: string, writer: Writer | null): void {
  if (writer) sessionFor(id).writer = writer;
  else {
    const session = sessions.get(id);
    if (session) session.writer = undefined;
  }
}

function markTerminalOpened(session: Session, opened: OpenedTerminal): void {
  session.opened = opened;
  session.ended = false;
  const pending = session.pending.get(opened.instanceId);
  session.pending.clear();
  if (pending) deliver(session, pending);
}

export function markTerminalClosed(id: string, instanceId: string): void {
  const session = sessions.get(id);
  if (!session || session.opened?.instanceId !== instanceId) return;
  session.opened = undefined;
  session.ended = true;
}

export function getOpenedTerminal(id: string): OpenedTerminal | undefined {
  return sessions.get(id)?.opened;
}

export function hasTerminalSession(id: string): boolean {
  return !!getOpenedTerminal(id);
}

/** Share pending IPC across React remounts. Only a user-created new installer
 * tab may reserve a new PTY. A completed installer remains a replay surface. */
export function openTerminalSession(args: {
  id: string;
  cwd: string;
  cols: number;
  rows: number;
  purpose?: TerminalPurpose;
}): Promise<OpenedTerminal | null> {
  const { id, purpose = "interactive" } = args;
  const session = sessionFor(id);
  // Apply the same purpose check as terminal_open even when no new IPC is
  // needed. An existing interactive PTY cannot become an installer.
  if (session.purpose && session.purpose !== purpose) {
    return Promise.reject(new Error("CLI_TERMINAL_EXITED"));
  }
  if (session.opening) return session.opening;
  if (session.opened) return Promise.resolve(session.opened);
  if (session.purpose === "installer" && session.ended) return Promise.resolve(null);
  session.purpose = purpose;
  session.opening = ensureTerminalOutputListener()
    .then(async () => {
      if (sessions.get(id) !== session) return null;
      const opened = await ipc.terminalOpen(args);
      if (sessions.get(id) !== session) {
        // Close raced the open response. Tab IDs are globally unique and
        // never reused after removal. An in-flight replacement owns its ID.
        if (!sessions.has(id)) await ipc.terminalClose(id);
        return null;
      }
      markTerminalOpened(session, opened);
      return session.opened ?? null;
    })
    .finally(() => {
      session.opening = undefined;
      session.pending.clear();
    });
  return session.opening;
}

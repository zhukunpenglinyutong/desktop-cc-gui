import { ipc } from "@/lib/ipc";
import { listenTerminalOutput } from "@/lib/events";

/**
 * Backend PTY sessions outlive their xterm view (dock collapse and tab
 * switches remount the view). Output accumulates here in between so nothing
 * is lost; a (re)mounting view replays the backlog. Module-level on purpose:
 * these mutate at PTY frequency and must never go through React state.
 */
const MAX_BUFFER_CHARS = 200_000;

const buffers = new Map<string, string>();
const writers = new Map<string, (data: string) => void>();
const openSessions = new Set<string>();
let listening = false;

function trimBacklog(text: string): string {
  const cut = text.length - MAX_BUFFER_CHARS;
  if (cut <= 0) return text;
  // A UTF-16 slice through an emoji would replay an isolated low surrogate.
  const code = text.charCodeAt(cut);
  return text.slice(code >= 0xdc00 && code <= 0xdfff ? cut + 1 : cut);
}

/** One global `terminal://output` subscription; idempotent. */
export function ensureTerminalOutputListener(): void {
  if (listening) return;
  listening = true;
  void listenTerminalOutput((chunks) => {
    for (const { id, data } of chunks) {
      if (!hasTerminalTab(id)) continue;
      const next = (buffers.get(id) ?? "") + data;
      buffers.set(id, trimBacklog(next));
      writers.get(id)?.(data);
    }
  });
}

/** A tab may receive output before its first xterm view, while hidden, or
 *  while the PTY is restarting. Only the tab's lifetime gates that output. */
export function registerTerminalTab(id: string): void {
  if (!buffers.has(id)) buffers.set(id, "");
}

export function hasTerminalTab(id: string): boolean {
  return buffers.has(id);
}

/** Tab ids are globally unique. A close can reach the backend before an
 *  already requested open. Retire that late PTY without touching hidden tabs. */
export async function openTerminalTab(args: Parameters<typeof ipc.terminalOpen>[0]): Promise<boolean> {
  if (!hasTerminalTab(args.id)) return false;
  await ipc.terminalOpen(args);
  if (!hasTerminalTab(args.id)) {
    await ipc.terminalClose(args.id);
    return false;
  }
  markTerminalOpened(args.id);
  return true;
}

/** Buffered output for replay on view (re)mount. */
export function terminalBacklog(id: string): string {
  return buffers.get(id) ?? "";
}

/** Drop all frontend state for a session (tab closed / workspace removed). */
export function clearTerminalSessionState(id: string): void {
  buffers.delete(id);
  writers.delete(id);
  openSessions.delete(id);
}

/** Register the live xterm writer for a session; `null` unregisters. */
export function setTerminalWriter(id: string, writer: ((data: string) => void) | null): void {
  if (writer) {
    registerTerminalTab(id);
    writers.set(id, writer);
  } else {
    writers.delete(id);
  }
}

export function markTerminalOpened(id: string): void {
  openSessions.add(id);
}

export function markTerminalClosed(id: string): void {
  openSessions.delete(id);
}

/** Whether the backend confirmed a live PTY for this id. */
export function hasTerminalSession(id: string): boolean {
  return openSessions.has(id);
}

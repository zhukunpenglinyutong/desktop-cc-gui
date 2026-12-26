type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

interface Entry {
  revision: string;
  page: string;
  size: number;
}

const MAX_ENTRIES = 32;
const MAX_BYTES = 16 * 1024 * 1024;

/** Cache complete latest pages only; a revision is always validated by the host. */
export class RemoteHistoryCache {
  private entries = new Map<string, Entry>();
  private bytes = 0;
  private pending = new Map<string, symbol>();

  async request<T>(command: string, args: Record<string, unknown> | undefined, invoke: Invoke): Promise<T> {
    const key = this.key(command, args);
    if (!key || !args) return invoke<T>(command, args);

    const previous = this.entries.get(key);
    const request = Symbol();
    this.pending.set(key, request);
    try {
      const response = await invoke<T>(command, { ...args, historyRevision: previous?.revision ?? "" });
      if (!response || typeof response !== "object") return response;
      const page = response as Record<string, unknown>;
      const current = this.pending.get(key) === request;
      if (page.historyUnchanged === true) {
        if (!previous || page.historyRevision !== previous.revision) {
          throw new Error("Remote history confirmation does not match a cached page");
        }
        if (current) this.put(key, previous);
        return JSON.parse(previous.page) as T;
      }
      if (current) {
        if (typeof page.historyRevision === "string" && page.historyRevision &&
            Array.isArray(page.messages) && Array.isArray(page.subagentHistory)) {
          const serialized = JSON.stringify(page);
          this.put(key, { revision: page.historyRevision, page: serialized, size: serialized.length * 2 });
        } else {
          this.remove(key);
        }
      }
      return response;
    } finally {
      if (this.pending.get(key) === request) this.pending.delete(key);
    }
  }

  private key(command: string, args: Record<string, unknown> | undefined): string | undefined {
    if (!args || (command !== "load_session_page" && command !== "load_remote_session_page") ||
        args.beforeSeq != null || "historyRevision" in args || "mobileHistoryRevision" in args ||
        typeof args.engine !== "string" || typeof args.sessionId !== "string") return undefined;
    if (command === "load_remote_session_page" &&
        (typeof args.workspacePath !== "string" || typeof args.remotePath !== "string")) return undefined;
    return JSON.stringify([command, args.engine, args.sessionId, args.workspacePath, args.remotePath, args.limit]);
  }

  private put(key: string, entry: Entry): void {
    this.remove(key);
    if (entry.size > MAX_BYTES) return;
    this.entries.set(key, entry);
    this.bytes += entry.size;
    while (this.entries.size > MAX_ENTRIES || this.bytes > MAX_BYTES) {
      const oldest = this.entries.keys().next().value;
      if (oldest === undefined) break;
      this.remove(oldest);
      this.pending.delete(oldest);
    }
  }

  private remove(key: string): void {
    const entry = this.entries.get(key);
    if (!entry) return;
    this.entries.delete(key);
    this.bytes -= entry.size;
  }
}

export interface InputQueueOptions {
  /** Write one chunk to the live PTY. */
  write: (data: string) => Promise<void>;
  /** (Re)open the PTY session; idempotent on the backend. */
  reopen: () => Promise<void>;
  /** Whether a write failure means the PTY is gone, so the shell must be respawned. */
  isSessionGone: (error: unknown) => boolean;
  onError?: (error: unknown) => void;
}

export interface TerminalInputQueue {
  /** Queue terminal input; resolves once everything queued so far is written. */
  send: (data: string) => Promise<void>;
  /** A startup command is never coalesced with typing or retried on another PTY. */
  submit: (writeOnce: () => Promise<void>) => Promise<void>;
  cancel: () => void;
}

interface Submission {
  writeOnce: () => Promise<void>;
  resolve: () => void;
  reject: (error: unknown) => void;
}

/**
 * Ordered PTY input. Tauri commands are async and may start out of call order
 * (see `lib/ipc.ts`), so one in-flight write at a time is what keeps typed
 * bytes in sequence; input that arrives meanwhile is coalesced into the next
 * write instead of racing the current one. Keystrokes therefore cost one IPC
 * round trip per burst rather than one per key.
 *
 * A failure caused by a dead shell ("Terminal session not found", e.g. after
 * `exit` or Ctrl-D) reopens the session and resends the same chunk, so input
 * typed into a freshly exited shell is not lost.
 */
export function createInputQueue({
  write,
  reopen,
  isSessionGone,
  onError,
}: InputQueueOptions): TerminalInputQueue {
  // Coalesce only adjacent keystrokes. A startup command takes its place in
  // the queue immediately, even when an earlier write is still blocked.
  const pending: (string | Submission)[] = [];
  let draining: Promise<void> | null = null;
  let cancelled = false;

  const discardPending = () => {
    for (const item of pending) {
      if (typeof item !== "string") item.resolve();
    }
    pending.length = 0;
  };

  const drain = async () => {
    try {
      while (!cancelled && pending.length) {
        const chunk = pending.shift()!;
        if (typeof chunk !== "string") {
          try {
            await chunk.writeOnce();
            chunk.resolve();
          } catch (error) {
            chunk.reject(error);
          }
          continue;
        }
        try {
          await write(chunk);
        } catch (error) {
          if (cancelled) return;
          if (!isSessionGone(error)) {
            onError?.(error);
            continue;
          }
          try {
            await reopen();
            if (cancelled) return;
            await write(chunk);
          } catch (retryError) {
            // One recovery attempt per burst. Queued input must not cause a
            // sequence of opens if the replacement has already failed.
            discardPending();
            if (!cancelled) onError?.(retryError);
          }
        }
      }
    } finally {
      draining = null;
    }
  };

  return {
    send(data) {
      if (cancelled || !data) return Promise.resolve();
      const last = pending.at(-1);
      if (typeof last === "string") pending[pending.length - 1] = last + data;
      else pending.push(data);
      draining ??= drain();
      return draining;
    },
    submit(writeOnce) {
      if (cancelled) return Promise.resolve();
      return new Promise<void>((resolve, reject) => {
        pending.push({ writeOnce, resolve, reject });
        draining ??= drain();
      });
    },
    cancel() {
      cancelled = true;
      discardPending();
    },
  };
}

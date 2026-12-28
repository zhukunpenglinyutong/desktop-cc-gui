import { sessionKey, type ActiveSession } from "./persistence";
import { patchSession } from "./stream";
import { mergeUsage, parseUsage } from "../usage";
import type { ChatStore } from "./types";
import type { MessagingDeps } from "./messaging";
import type { SendPrompt } from "./message-send";
import { resolveKey } from "./message-queue-actions";

function watchCompaction(
  { get, subscribe }: MessagingDeps,
  targetKey: string,
  targetTab: ActiveSession,
) {
  // Track the compaction turn completion so callers (and UI) can await it.
  let cleanup: (() => void) | undefined;
  const completionPromise = new Promise<void>((resolve) => {
    let started = false;
    let timeoutId: ReturnType<typeof setTimeout> | null = null;
    const unsub = subscribe(() => {
      const currentStreaming = get().streamingByKey;
      const isStreaming = Boolean(
        currentStreaming[targetKey] ||
          (targetTab.sessionId &&
            currentStreaming[
              sessionKey(
                targetTab.engine,
                targetTab.sessionId,
                targetTab.workspacePath,
              )
            ]),
      );
      if (isStreaming) {
        started = true;
      } else if (started) {
        done();
      }
    });

    const done = () => {
      if (timeoutId) clearTimeout(timeoutId);
      unsub();
      resolve();
    };

    timeoutId = setTimeout(done, 120_000);
    cleanup = () => {
      if (timeoutId) clearTimeout(timeoutId);
      unsub();
    };
  });
  return { completionPromise, cancel: () => cleanup?.() };
}

export function createCompactContext(deps: MessagingDeps, sendPrompt: SendPrompt): ChatStore["compactContext"] {
  const { get, set } = deps;
  return async (key, options) => {
    const { active, streamingByKey, openTabs } = get();
    const targetKey = resolveKey(key, active);
    if (!targetKey) return;
    if (streamingByKey[targetKey]) return;
    const source = options?.source ?? active;
    const targetTab = source && resolveKey(undefined, source) === targetKey
      ? openTabs.find(tab => tab.workspacePath === source.workspacePath &&
          resolveKey(undefined, tab) === targetKey && tab.permission === source.permission)
      : openTabs.find(tab => resolveKey(undefined, tab) === targetKey);
    if (!targetTab) return;

    // The tail status strip swaps its label for the whole run. `automatic`
    // stays false: this is a /compact turn we own, so the settle path below
    // (and the done/end handlers) clear it. The engine's own mid-turn
    // compaction events are the only producer of automatic: true, and they
    // must not take ownership of this flag. `trigger` records who asked.
    const compaction = {
      automatic: false,
      startedAt: Date.now(),
      trigger: options?.trigger ?? "manual" as const,
    };
    patchSession(set, targetKey, { compaction });
    const clearOwnMarker = () => {
      if (get().bySession[targetKey]?.compaction === compaction) {
        patchSession(set, targetKey, { compaction: null });
      }
    };

    const { completionPromise, cancel } = watchCompaction(deps, targetKey, targetTab);
    try {
      if (!await sendPrompt(targetTab, "/compact", [], { nativeCompact: true })) {
        cancel();
        clearOwnMarker();
        return;
      }
    } catch (error) {
      cancel();
      clearOwnMarker();
      throw error;
    }

    await completionPromise;
    // After compaction turn finishes, wait briefly for engine to persist session file,
    // then refresh session usage snapshot.
    await new Promise((r) => setTimeout(r, 400));
    // The originating tab may now be closed. Never switch the target
    // to the foreground or clear a newer turn's indicator.
    try {
      await get().refreshSessionUsage(targetKey);
    } finally {
      clearOwnMarker();
    }
  };
}

export function createRefreshSessionUsage({ get, set, loadHistoryPage }: MessagingDeps): ChatStore["refreshSessionUsage"] {
  return async (key) => {
    const { active, openTabs } = get();
    const targetKey = resolveKey(key, active);
    if (!targetKey) return;
    // A background/closed tab must never fall back to the active session.
    const targetTab = openTabs.find(
      (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === targetKey,
    );
    const slashIdx = targetKey.indexOf("/");
    const engine = targetTab?.engine ?? targetKey.slice(0, slashIdx);
    const sessionId = targetTab?.sessionId ?? targetKey.slice(slashIdx + 1);
    if (targetKey.startsWith("new:") || slashIdx < 1 || !engine || !sessionId) return;
    const before = get().bySession[targetKey];
    if (!before) return;
    const beforeTotal = parseUsage(before.usage)?.total ?? null;

    try {
      // The engine flushes a turn's final usage into the transcript file a
      // moment after the settle event fires, so a read that still shows the
      // pre-turn snapshot is retried briefly instead of leaving the meter
      // stale. A read that resolves *behind* a newer live report is dropped
      // outright — live data wins and the file catches up on a later
      // refresh; patching it back would resurrect the stale totals and drop
      // the live context window.
      //
      // "Newer" is decided by object identity, not by comparing totals: a
      // claude result line carries the turn's *summed* billing (every
      // request of the turn added up), so the settled value is always
      // larger than the file's occupancy snapshot. A magnitude test would
      // therefore read every claude re-read as stale and leave the meter
      // parked on the sum, far past the window it is measured against.
      for (let attempt = 0; attempt < 3; attempt += 1) {
        const page = await loadHistoryPage(
          engine,
          sessionId,
          targetTab?.workspacePath ?? "",
          100,
        );
        const latestUsage =
          page.messages.findLast((m) => m.usage)?.usage ?? page.latestUsage ?? null;
        if (!latestUsage) return;
        const current = get().bySession[targetKey]?.usage;
        // A report that landed while this read was in flight replaced the
        // usage object; anything else left it untouched (patches spread the
        // session and pass `usage` through by reference).
        if (current !== before.usage) return;
        const latestTotal = parseUsage(latestUsage)?.total ?? null;
        if (beforeTotal !== null && latestTotal === beforeTotal && attempt < 2) {
          const wait = Promise.withResolvers<void>();
          setTimeout(wait.resolve, 300);
          await wait.promise;
          continue;
        }
        // The transcript carries the API's per-message usage and no window;
        // only the live result line reports one. Keep the window already
        // known for this session so the gauge holds its scale.
        patchSession(set, targetKey, {
          usage: mergeUsage(latestUsage, current),
        });
        return;
      }
    } catch (error) {
      console.error("Failed to refresh session usage:", error);
    }
  };
}

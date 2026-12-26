import { useCallback, useEffect, useSyncExternalStore } from "react";
import { ipc, type CliVersionStatus, type ExpectedUpdate, type InstallTab } from "@/lib/ipc";
import { notifyCliConfigChanged, type EngineId } from "./providers";

/**
 * Session-local store for managed-CLI version status, one entry per engine.
 * The CLI 管理 header and the DSH host card both read it, so probes are
 * deduped: switching engine pages repaints from cache instantly and only
 * soft-refreshes in the background, and concurrent consumers share one
 * in-flight probe. No polling — refresh happens on page mount and explicit
 * user action only. Desktop-bundled Codex skips the npm registry probe.
 */

interface Entry {
  status: CliVersionStatus | null;
  /** A probe is in flight; a cached status stays visible meanwhile. */
  loading: boolean;
  error: string | null;
  updating: boolean;
  updateError: string | null;
  inflight: Promise<void> | null;
}

const EMPTY: Entry = {
  status: null,
  loading: false,
  error: null,
  updating: false,
  updateError: null,
  inflight: null,
};

const entries = new Map<string, Entry>();
const listeners = new Set<() => void>();

function patch(engine: EngineId, partial: Partial<Entry>) {
  entries.set(engine, { ...(entries.get(engine) ?? EMPTY), ...partial });
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** Read the header's result without starting another CLI or registry probe. */
export function useCachedCliStatus(engine: EngineId) {
  return useSyncExternalStore(subscribe, () => entries.get(engine)?.status ?? null);
}

/** Explicit refresh or a changed path supersedes any older probe. Its late
 * completion cannot overwrite the new path or clear the new loading state. */
function refresh(engine: EngineId, refreshPaths = false): Promise<void> {
  const current = entries.get(engine) ?? EMPTY;
  // The installer owns the next authoritative refresh. A remount must
  // not launch a --version probe against files being replaced.
  if (current.updating) return Promise.resolve();
  if (current.inflight && !refreshPaths) return current.inflight;
  const task: Promise<void> = Promise.resolve()
    .then(() => {
      if (entries.get(engine)?.inflight !== task) return;
      return refreshPaths ? ipc.cliVersionStatus(engine, true) : ipc.cliVersionStatus(engine);
    })
    .then((status) => {
      if (entries.get(engine)?.inflight !== task) return;
      patch(engine, { status, loading: false, error: null, inflight: null });
    }, (e) => {
      if (entries.get(engine)?.inflight !== task) return;
      patch(engine, {
        status: null, loading: false, inflight: null,
        error: e instanceof Error ? e.message : String(e),
      });
    });
  patch(engine, { loading: true, inflight: task, ...(refreshPaths && { status: null }) });
  return task;
}

export function refreshCodexPath() {
  return refresh("codex", true);
}

/** Reconcile the engine picker after a manual rescan or any install attempt. */
async function recheck(engine: EngineId) {
  await refresh(engine, true);
  if (engine === "codex") notifyCliConfigChanged();
}

/** Both npm and visible installers finish through the backend. Keep their
 * result separate from the independent status probe, including on remount. */
async function update(engine: EngineId, runId: string, expected: ExpectedUpdate, terminal?: InstallTab) {
  if (entries.get(engine)?.updating) throw new Error("CLI_PLAN_CHANGED");
  patch(engine, { updating: true, updateError: null, inflight: null, loading: false });
  try {
    const result = await ipc.cliUpdate(engine, runId, expected, terminal);
    if (!result?.ok || !result.version || !result.executablePath) {
      throw new Error("CLI_VERIFY_FAILED");
    }
  } catch (error) {
    patch(engine, { updateError: error instanceof Error ? error.message : String(error) });
    throw error;
  } finally {
    patch(engine, { updating: false });
    await recheck(engine);
  }
}

/** What the hook hands to components: latest probe state + actions. */
export interface CliVersionStatusView {
  status: CliVersionStatus | null;
  loading: boolean;
  error: string | null;
  updating: boolean;
  refresh: () => void;
  update: (runId: string, expected: ExpectedUpdate, terminal?: InstallTab) => Promise<void>;
}

export function useCliVersionStatus(engine: EngineId): CliVersionStatusView {
  useEffect(() => {
    void refresh(engine);
  }, [engine]);
  const entry = useSyncExternalStore(subscribe, () => entries.get(engine) ?? EMPTY);
  return {
    status: entry.status,
    loading: entry.loading,
    error: entry.updateError ?? entry.error,
    updating: entry.updating,
    refresh: useCallback(() => void recheck(engine), [engine]),
    update: useCallback(
      (runId: string, expected: ExpectedUpdate, terminal?: InstallTab) =>
        update(engine, runId, expected, terminal),
      [engine],
    ),
  };
}

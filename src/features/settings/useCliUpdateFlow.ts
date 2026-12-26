import { useCallback, useEffect, useRef, useState } from "react";
import { subscribeTauriEvent } from "@/hooks/use-tauri-event";
import { listenCliUpdateProgress } from "@/lib/events";
import { ipc, type CliUpdatePlan } from "@/lib/ipc";
import { launchCliInstallInTerminal, type CliTerminalLaunch } from "./cliInstallTerminal";
import type { EngineId } from "./providers";
import { useCliVersionStatus } from "./useCliVersionStatus";

/**
 * One-click CLI install/update flow behind the confirm dialog:
 * idle → planning → ready → running → done | error. `begin` asks the
 * backend for the exact execution plan (command preview + manual
 * fallback); `confirm` stamps a runId, subscribes to the streamed
 * `cli://update-progress` events for that run, and drives the shared
 * version store's update (which keeps the header pill on 更新中… and
 * re-probes the version afterwards).
 *
 * Native installers use a dedicated PTY for output. The same backend
 * invocation verifies both channels even if the dialog is dismissed.
 *
 * The listener only exists while a run is active — idle settings pages
 * pay nothing.
 */

export type CliUpdateFlowStatus =
  | "idle"
  | "planning"
  | "ready"
  /** Reserving the installer PTY: the confirm button stays off. */
  | "launching"
  | "running"
  | "terminal"
  | "done"
  | "error";

/** Why a terminal launch did not start (rendered from i18n by the dialog). */
export type CliUpdateNotice = "no-workspace" | "terminal-unavailable";

export interface CliUpdateLogLine {
  stream: "stdout" | "stderr";
  text: string;
}

/** Older lines are dropped so a chatty installer can't grow memory. */
const MAX_LOG_LINES = 200;

export interface CliUpdateFlowState {
  status: CliUpdateFlowStatus;
  plan: CliUpdatePlan | null;
  error: string | null;
  notice: CliUpdateNotice | null;
  runId: string | null;
  logs: CliUpdateLogLine[];
}

const IDLE: CliUpdateFlowState = {
  status: "idle",
  plan: null,
  error: null,
  notice: null,
  runId: null,
  logs: [],
};

export interface CliUpdateFlow {
  state: CliUpdateFlowState;
  /** Open the dialog and fetch the execution plan. */
  begin: () => Promise<void>;
  /** Run the planned command, streaming output into the dialog. */
  confirm: () => Promise<void>;
  /** Close the dialog (a no-op while a run is active). */
  close: () => void;
}

export function useCliUpdateFlow(
  engine: EngineId,
  callbacks?: { onSuccess?: () => void; onError?: (message: string) => void },
): CliUpdateFlow {
  const { update, updating, refresh } = useCliVersionStatus(engine);
  const [state, setState] = useState<CliUpdateFlowState>(IDLE);
  const callbacksRef = useRef(callbacks);
  /** Guard same-tick double clicks before React commits the busy state. */
  const launchingRef = useRef(false);
  /** Bumped by close/begin: a launch that settles afterwards must not
   *  reopen a dialog the user dismissed. */
  const generationRef = useRef(0);
  useEffect(() => {
    callbacksRef.current = callbacks;
  });

  useEffect(() => {
    setState(IDLE);
    return () => {
      generationRef.current += 1;
      launchingRef.current = false;
    };
  }, [engine]);

  // Subscribe only for the duration of a run; events carry the runId, so a
  // stale/other-engine run can never leak lines into this dialog.
  const running = state.status === "running";
  useEffect(() => {
    if (!running) return;
    // subscribeTauriEvent also covers the race where this teardown runs
    // before the listen promise resolves (late unlistener fires at once).
    return subscribeTauriEvent(() =>
      listenCliUpdateProgress((events) => {
        setState((cur) => {
          if (cur.runId === null) return cur;
          let logs = cur.logs;
          for (const event of events) {
            if (event.runId !== cur.runId) continue;
            if (event.phase === "stdout" || event.phase === "stderr") {
              logs = [...logs, { stream: event.phase, text: event.line ?? "" }];
            }
          }
          if (logs === cur.logs) return cur;
          if (logs.length > MAX_LOG_LINES) logs = logs.slice(-MAX_LOG_LINES);
          return { ...cur, logs };
        });
      }),
    );
  }, [running]);

  const begin = useCallback(async () => {
    if (updating || state.status === "running") return;
    const generation = ++generationRef.current;
    setState({ ...IDLE, status: "planning" });
    try {
      const plan = await ipc.cliUpdatePlan(engine);
      if (generation !== generationRef.current) return;
      setState({ ...IDLE, status: "ready", plan });
    } catch (e) {
      if (generation !== generationRef.current) return;
      const message = e instanceof Error ? e.message : String(e);
      setState({ ...IDLE, status: "error", error: message });
      callbacksRef.current?.onError?.(message);
    }
  }, [engine, state.status, updating]);

  const confirm = useCallback(async () => {
    const plan = state.plan;
    if (state.status !== "ready" || !plan?.canRun || plan.engine !== engine ||
        (plan.kind !== "npm" && plan.kind !== "native") || updating || launchingRef.current) return;

    launchingRef.current = true;
    const generation = generationRef.current;
    const runId = `${engine}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const { kind, action, selectedPath, targetVersion, willStopIdle, command } = plan;
    const expected = { kind, action, selectedPath, targetVersion, willStopIdle, command };
    let launch: CliTerminalLaunch | undefined;
    let submitted = false;
    try {
      if (kind === "native") {
        setState((cur) => ({ ...cur, status: "launching" }));
        launch = await launchCliInstallInTerminal();
        if (generation !== generationRef.current) {
          if (launch.ok) launch.release();
          return;
        }
        if (!launch.ok) {
          const notice = launch.reason;
          setState((cur) => ({ ...cur, status: "error", notice }));
          refresh();
          return;
        }
      }

      setState((cur) => ({ ...cur, status: launch ? "terminal" : "running", runId, logs: [] }));
      submitted = true;
      await update(runId, expected, launch?.ok ? launch.tab : undefined);
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      if (!submitted) refresh();
      // Validation may reject before the backend consumes a reservation.
      // Preserve the output of actual installer runs, including failures.
      if (launch?.ok && !/^CLI_(INSTALL_|TERMINAL_EXITED|PATH_MISMATCH|VERSION_MISMATCH)/.test(message)) {
        launch.release();
      }
      if (generation !== generationRef.current) return;
      setState((cur) => ({ ...cur, status: "error", error: message }));
      callbacksRef.current?.onError?.(message);
      return;
    } finally {
      if (generation === generationRef.current) launchingRef.current = false;
    }
    if (generation !== generationRef.current) return;
    setState((cur) => ({ ...cur, status: "done" }));
    callbacksRef.current?.onSuccess?.();
  }, [engine, refresh, state.plan, state.status, update, updating]);

  const close = useCallback(() => {
    if (state.status === "running") return;
    generationRef.current += 1;
    launchingRef.current = false;
    setState(IDLE);
  }, [state.status]);

  return { state, begin, confirm, close };
}

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { subscribeTauriEvent } from "@/hooks/use-tauri-event";
import { listenCliUpdateProgress, type CliUpdateProgress } from "@/lib/events";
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

function appendRunLogs(state: CliUpdateFlowState, events: CliUpdateProgress[]): CliUpdateFlowState {
  if (state.status !== "running" || state.runId === null) return state;
  // Only the newest matching lines can survive. Allocate one bounded batch.
  const batch: CliUpdateLogLine[] = [];
  for (let i = events.length - 1; i >= 0 && batch.length < MAX_LOG_LINES; i--) {
    const event = events[i];
    if (event.runId !== state.runId) continue;
    if (event.phase !== "stdout" && event.phase !== "stderr") continue;
    batch.push({ stream: event.phase, text: event.line ?? "" });
  }
  if (!batch.length) return state;
  const logs = [...state.logs, ...batch.reverse()].slice(-MAX_LOG_LINES);
  return { ...state, logs };
}

function useUpdateLogs(
  running: boolean,
  setState: React.Dispatch<React.SetStateAction<CliUpdateFlowState>>,
) {
  useEffect(() => {
    if (!running) return;
    // subscribeTauriEvent also covers the race where this teardown runs
    // before the listen promise resolves (late unlistener fires at once).
    return subscribeTauriEvent(() =>
      listenCliUpdateProgress((events) => {
        setState((current) => appendRunLogs(current, events));
      }),
    );
  }, [running, setState]);
}

type FlowCallbacks = { onSuccess?: () => void; onError?: (message: string) => void };

export function useCliUpdateFlow(engine: EngineId, callbacks?: FlowCallbacks): CliUpdateFlow {
  const { update, updating, refresh } = useCliVersionStatus(engine);
  const [state, setState] = useState<CliUpdateFlowState>(IDLE);
  const callbacksRef = useRef(callbacks);
  // The ref invalidates async completions synchronously. Each rendered set
  // of handlers also owns a generation, even if a retry returns the same plan.
  const generationRef = useRef(0);
  const [viewGeneration, setViewGeneration] = useState(0);
  const planRef = useRef<CliUpdatePlan | null>(null);
  const active = useRef<{ status: "running" | "launching" } | null>(null);
  useUpdateLogs(state.status === "running", setState);
  useLayoutEffect(() => {
    callbacksRef.current = callbacks;
  });

  useLayoutEffect(() => {
    setViewGeneration(generationRef.current);
    setState(IDLE);
    return () => {
      generationRef.current++;
      planRef.current = null;
      active.current = null;
    };
  }, [engine]);

  const begin = useCallback(async () => {
    if (viewGeneration !== generationRef.current || updating || active.current) return;
    const generation = ++generationRef.current;
    setViewGeneration(generation);
    planRef.current = null;
    setState({ ...IDLE, status: "planning" });
    try {
      const plan = await ipc.cliUpdatePlan(engine);
      if (generation !== generationRef.current) return;
      planRef.current = plan;
      setState({ ...IDLE, status: "ready", plan });
    } catch (e) {
      if (generation !== generationRef.current) return;
      const message = e instanceof Error ? e.message : String(e);
      if (message === "CLI_PLAN_CHANGED") refresh();
      setState({ ...IDLE, status: "error", error: message });
      callbacksRef.current?.onError?.(message);
    }
  }, [engine, refresh, updating, viewGeneration]);

  const confirm = useCallback(async () => {
    const plan = state.plan;
    if (viewGeneration !== generationRef.current || state.status !== "ready" ||
        !plan?.canRun || plan !== planRef.current || plan.engine !== engine ||
        (plan.kind !== "npm" && plan.kind !== "native") || updating || active.current) return;

    const run = { status: plan.kind === "native" ? "launching" as const : "running" as const };
    active.current = run;
    planRef.current = null;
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
      // Only explicit preflight rejections prove the reservation is unused.
      // Verification and transport errors can follow an actual installer run.
      if (launch?.ok && ["CLI_PLAN_CHANGED", "CLI_MANUAL_UPDATE", "CLI_NATIVE_VERSION_UNAVAILABLE",
        "CLI_PATH_CONFLICT"].includes(message)) {
        launch.release();
      }
      if (generation !== generationRef.current) return;
      if (!submitted) refresh();
      setState((cur) => ({
        ...(message === "CLI_PLAN_CHANGED" ? IDLE : cur), status: "error", error: message,
      }));
      callbacksRef.current?.onError?.(message);
      return;
    } finally {
      if (active.current === run) active.current = null;
    }
    if (generation !== generationRef.current) return;
    setState((cur) => ({ ...cur, status: "done" }));
    callbacksRef.current?.onSuccess?.();
  }, [engine, refresh, state.plan, state.status, update, updating, viewGeneration]);

  const close = useCallback(() => {
    if (viewGeneration !== generationRef.current || active.current?.status === "running") return;
    setViewGeneration(++generationRef.current);
    planRef.current = null;
    active.current = null;
    setState(IDLE);
  }, [viewGeneration]);

  return { state, begin, confirm, close };
}

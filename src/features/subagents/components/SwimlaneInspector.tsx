import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import ArrowUpRight from "lucide-react/dist/esm/icons/arrow-up-right";
import X from "lucide-react/dist/esm/icons/x";
import { AnimatePresence, motion, useIsPresent, useReducedMotion } from "motion/react";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { LiveElapsed } from "@/features/chat/components/LiveElapsed";
import { sessionKey, type ActiveSession } from "@/features/chat/store/persistence";
import { useChatStore } from "@/features/chat/store";
import { ipc } from "@/lib/ipc";
import { cx } from "@/utils/cx";
import { ModelBadge } from "./ModelBadge";
import { RunToolGroup } from "./RunToolGroup";
import { SwimlaneActivity } from "./SwimlaneActivity";
import { SwimlaneStatusIcon } from "./SwimlaneStatusIcon";
import { SwimlaneStopButton, taskControlKey, type SwimlaneTaskStop } from "./SwimlaneTaskStop";
import { useTaskHistoryOutput } from "./use-task-history-output";
import { TaskPromptBubble } from "./TaskPromptBubble";
import type { SwimlaneSelection, SwimlaneViewState } from "./swimlane-node";

interface InspectorProps {
  node: SwimlaneSelection;
  target: ActiveSession;
  viewState: SwimlaneViewState;
  stop: SwimlaneTaskStop;
  onOpenChanges: (path?: string) => void;
  onOpenWorkbench?: () => void;
}

function taskBinding(node: SwimlaneSelection) {
  return node.lane === "subagent" ? node.agent : node.lane === "background" ? node.task : undefined;
}

function taskSampleOwner(target: ActiveSession, node: SwimlaneSelection) {
  const binding = taskBinding(node);
  return JSON.stringify([
    target.engine,
    target.sessionId,
    target.workspacePath,
    node.key,
    binding?.nativeTaskId,
    binding?.toolCallId,
  ]);
}

export function SwimlaneInspectorFrame({ children, inspector, onClose, suspended = false }: {
  children: ReactNode;
  inspector?: InspectorProps;
  onClose: () => void;
  suspended?: boolean;
}) {
  const reduceMotion = useReducedMotion();
  const trackRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLElement>();
  const drawerRef = useRef<HTMLElement>(null);
  const detail = suspended ? undefined : inspector;
  const detailKey = detail?.node.key;
  const binding = detail && taskBinding(detail.node);
  const scope = detail?.target;
  useLayoutEffect(() => {
    if (!detailKey) return;
    const focus = document.activeElement;
    if (focus instanceof HTMLElement && trackRef.current?.contains(focus)) triggerRef.current = focus;
    drawerRef.current?.focus({ preventScroll: true });
  }, [detailKey, scope?.engine, scope?.sessionId, scope?.workspacePath]);

  const close = () => {
    const trigger = triggerRef.current?.isConnected ? triggerRef.current : trackRef.current?.querySelector<HTMLElement>(
      '[data-swimlane-node][aria-pressed="true"], [data-swimlane-logs][aria-expanded="true"]',
    );
    triggerRef.current = undefined;
    trigger?.focus({ preventScroll: true });
    onClose();
  };

  return (
    <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
      <div ref={trackRef} className={cx(
        "absolute inset-0 flex min-h-0 flex-col transition-[bottom] duration-[180ms] ease-out motion-reduce:transition-none",
        detail && "bottom-[40%]",
      )}>
        {children}
      </div>
      {!suspended && (
        <AnimatePresence initial={false}>
          {detail && (
            <motion.aside
              ref={drawerRef}
              key="swimlane-inspector"
              initial={reduceMotion ? false : { y: "100%" }}
              animate={{ y: 0 }}
              exit={reduceMotion ? undefined : { y: "100%" }}
              transition={{ duration: reduceMotion ? 0 : 0.18, ease: "easeOut" }}
              role="region"
              aria-label={detail.node.title}
              tabIndex={-1}
              onKeyDown={(event) => {
                if (event.key !== "Escape") return;
                event.stopPropagation();
                close();
              }}
              data-testid="swimlane-node-detail"
              className="absolute inset-x-0 bottom-0 z-10 flex h-[40%] min-h-0 flex-col overflow-hidden rounded-t-xl border-t border-separator-border bg-background-primary-default outline-none"
            >
              <Inspector key={JSON.stringify([
                scope?.engine, scope?.sessionId, scope?.workspacePath, detailKey,
                binding?.nativeTaskId, binding?.nativeTaskRunId, binding?.toolCallId, binding?.nativeTaskRunAmbiguous,
              ])} {...detail} onClose={close} />
            </motion.aside>
          )}
        </AnimatePresence>
      )}
    </div>
  );
}

function Inspector({ node, target, viewState, stop, onClose, onOpenChanges, onOpenWorkbench }: InspectorProps & {
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const sessionStreaming = useChatStore((s) => s.bySession[sessionKey(target.engine, target.sessionId, target.workspacePath)]?.streaming);
  const [liveOutputUnavailable, setLiveOutputUnavailable] = useState(false);
  const present = useIsPresent();
  const { nativeTaskId, nativeTaskRunId, nativeTaskRunAmbiguous, toolCallId } = taskBinding(node) ?? {};
  const canStopTask = !!nativeTaskId && !!toolCallId && !nativeTaskRunAmbiguous;
  const task = present && node.lane === "background" ? node.task : undefined;
  const history = useTaskHistoryOutput(target, task);
  const sampleOwner = taskSampleOwner(target, node);
  const [sample, setSample] = useState<{ owner: string; runId?: string; output: string }>();
  const taskOutput = node.lane === "background" ? node.task.output : undefined;
  const [observedTaskOutput, setObservedTaskOutput] = useState<{ owner: string; value?: string; changed: boolean }>();
  const liveTask = task?.state === "active" && canStopTask ? nativeTaskId : undefined;

  useEffect(() => {
    setSample((current) => current?.owner === sampleOwner ? current : undefined);
    setLiveOutputUnavailable(false);
  }, [sampleOwner]);

  useEffect(() => {
    setObservedTaskOutput((current) => ({
      owner: sampleOwner,
      value: taskOutput,
      changed: current?.owner === sampleOwner && current.value !== taskOutput,
    }));
  }, [sampleOwner, taskOutput]);

  useEffect(() => {
    if (!liveTask || !toolCallId || target.engine !== "claude" || !target.sessionId) return;
    const session = target.sessionId;
    const owner = sampleOwner;
    const runId = nativeTaskRunId;
    let cancelled = false;
    let consecutiveFailures = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const refresh = async () => {
      try {
        const response = await ipc.controlClaudeTask(session, liveTask, false, nativeTaskRunId, toolCallId);
        if (cancelled) return;
        if (response?.output) setSample({ owner, runId, output: response.output });
        consecutiveFailures = 0;
        setLiveOutputUnavailable(false);
      } catch {
        if (cancelled) return;
        if (++consecutiveFailures >= 2) setLiveOutputUnavailable(true);
      }
      timer = setTimeout(() => void refresh(), 1000);
    };
    void refresh();
    return () => { cancelled = true; clearTimeout(timer); };
  }, [liveTask, nativeTaskRunId, sampleOwner, toolCallId, target.engine, target.sessionId]);

  const bodyRef = useCallback((element: HTMLDivElement | null) => {
    if (!element) return;
    if (viewState.detailKey === node.key) element.scrollTop = viewState.detailScrollTop ?? 0;
    else viewState.detailScrollTop = 0;
    viewState.detailKey = node.key;
  }, [node.key, viewState]);

  const stepCount = node.lane === "main" ? node.phase.steps.length
    : node.lane === "subagent" ? node.agent.activity?.length : undefined;
  const steps = stepCount !== undefined ? t("subagents.stepCount", { count: stepCount }) : undefined;
  const engine = CLI_DISPLAY_NAMES[target.engine] ?? target.engine;
  const model = node.lane === "subagent" ? node.agent.model : undefined;
  const role = node.lane === "subagent" ? node.agent.subagentType : node.lane === "background" ? node.task.taskType : undefined;
  const stopKey = canStopTask ? taskControlKey(node.key, nativeTaskId, nativeTaskRunId, toolCallId) : taskControlKey(node.key);
  const feedback = stop.state?.key === stopKey ? stop.state.status : undefined;
  const sampledOutput = sample?.owner === sampleOwner &&
    (sample.runId === nativeTaskRunId || (sample.runId === undefined && nativeTaskRunId !== undefined))
    ? sample.output : undefined;
  const taskOutputChanged = observedTaskOutput?.owner === sampleOwner && observedTaskOutput.changed;
  const authoritativeOutput = history.output !== taskOutput
    ? history.output
    : taskOutputChanged ? taskOutput : undefined;
  const output = authoritativeOutput ?? sampledOutput ?? taskOutput;
  const { startedAtMs, endedAtMs } = node;
  const hasElapsed = startedAtMs !== undefined && (node.state === "active" || endedAtMs !== undefined);

  return (
    <>
      <header className="shrink-0 border-b border-separator-border bg-background-primary-default px-3 py-2 sm:px-4">
        <div className="flex min-w-0 items-center gap-2">
          <SwimlaneStatusIcon state={node.state} />
          <h2 className="min-w-0 flex-1 truncate text-body-2-medium text-text-primary" title={node.title}>{node.title}</h2>
          {onOpenWorkbench && (
            <button type="button" onClick={onOpenWorkbench}
              className="inline-flex min-h-6 shrink-0 cursor-pointer items-center gap-1 rounded px-1.5 text-caption-1-medium text-text-secondary outline-none hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring">
              <ArrowUpRight className="size-3.5" aria-hidden />
              {t("subagents.fullView")}
            </button>
          )}
          <button type="button" aria-label={t("common.close")} title={t("common.close")} onClick={onClose}
            className="grid size-6 shrink-0 cursor-pointer place-items-center rounded text-foreground-icon-secondary outline-none hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring">
            <X className="size-4" aria-hidden />
          </button>
        </div>
        {(hasElapsed || steps) && (
          <div className="mt-0.5 flex items-center gap-1.5 text-caption-2-regular tabular-nums text-text-tertiary">
            {hasElapsed && (
              <span className="inline-flex items-center gap-1.5">
                <span>{t("subagents.elapsed")}</span>
                <LiveElapsed startedAtMs={startedAtMs} endedAtMs={endedAtMs} active={present && node.state === "active"} clock />
              </span>
            )}
            {hasElapsed && steps && <span aria-hidden>·</span>}
            {steps && <span>{steps}</span>}
          </div>
        )}
      </header>
      <div ref={bodyRef} className="flex min-h-0 flex-1 flex-col gap-2.5 overflow-y-auto overscroll-contain px-3 py-2.5 sm:px-4"
        onScroll={(event) => { viewState.detailScrollTop = event.currentTarget.scrollTop; }}
      >
        {feedback && feedback !== "pending" && (
          <p role="status" className={cx("text-caption-1-regular", feedback === "failed" ? "text-text-error-primary" : "text-text-secondary")}>
            {t(feedback === "failed" ? "subagents.stopUnavailable" : "subagents.stopRequested")}
          </p>
        )}
        {liveTask && liveOutputUnavailable && (
          <p role="status" className="text-caption-1-regular text-text-error-primary">{t("subagents.liveOutputUnavailable")}</p>
        )}
        {history.error && (
          <p role="status" className="text-caption-1-regular text-text-error-primary">{history.error}</p>
        )}
        {node.lane === "main" && (
          <ol className="space-y-2" data-testid="swimlane-phase-steps">
            {node.phase.steps.map((step) => (
              <li key={step.key}>
                <RunToolGroup tools={[{
                  ...step,
                  label: step.tool,
                  args: step.args ?? step.detail,
                  result: step.stdout === undefined ? step.result : undefined,
                }]} action={step.kind === "edit" && (
                  <button type="button" className="cursor-pointer rounded text-caption-1-medium text-text-secondary underline underline-offset-2 outline-none hover:text-text-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring"
                    onClick={() => onOpenChanges(step.editPath)}>
                    {t("chat.runOpenChanges")}
                  </button>
                )} />
              </li>
            ))}
          </ol>
        )}
        {node.lane === "subagent" && (
          <>
            <TaskPromptBubble prompt={node.agent.detail ?? node.agent.label} />
            {node.agent.activity && <SwimlaneActivity activity={node.agent.activity} />}
            {node.agent.result && (
              <p className="rounded-lg bg-background-secondary-default px-3 py-2 text-body-2-regular whitespace-pre-wrap text-text-primary [overflow-wrap:anywhere] select-text">
                {node.agent.result}
              </p>
            )}
          </>
        )}
        {node.lane === "background" && (
          <RunToolGroup label={t("subagents.commandGroup")} defaultOpen={node.task.isPersistent && node.state === "active"} tools={[{
            ...node.task,
            label: node.title,
            stdout: output,
            stderr: history.stderr ?? node.task.stderr,
          }]} />
        )}
      </div>
      <footer className="flex min-w-0 shrink-0 flex-wrap items-center gap-1.5 border-t border-separator-border bg-background-primary-default px-3 py-2 sm:px-4">
        <span className="min-w-0 truncate rounded-md bg-background-secondary-default px-1.5 py-0.5 text-caption-2-medium leading-4 text-text-secondary" title={engine}>{engine}</span>
        {model && <ModelBadge model={model} />}
        {role && role !== model && <span title={role} className="min-w-0 truncate text-caption-2-regular text-text-tertiary">{role}</span>}
        {steps && <span className="shrink-0 text-caption-2-regular tabular-nums text-text-tertiary">{steps}</span>}
        {node.lane !== "main" && node.state === "active" && (
          <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-1.5">
            <SwimlaneStopButton stop={stop} nodeKey={node.key} nativeTaskId={nativeTaskId} nativeTaskRunId={nativeTaskRunId}
              toolCallId={toolCallId} nativeTaskRunAmbiguous={nativeTaskRunAmbiguous} />
            {!canStopTask && sessionStreaming && (
              <SwimlaneStopButton stop={stop} nodeKey={node.key} wholeSession />
            )}
          </div>
        )}
      </footer>
    </>
  );
}

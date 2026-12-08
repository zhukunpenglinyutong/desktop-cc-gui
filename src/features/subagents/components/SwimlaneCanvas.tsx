"use client";

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import Check from "lucide-react/dist/esm/icons/check";
import AlertCircle from "lucide-react/dist/esm/icons/alert-circle";
import Pin from "lucide-react/dist/esm/icons/pin";
import Terminal from "lucide-react/dist/esm/icons/terminal";
import X from "lucide-react/dist/esm/icons/x";
import { cx } from "@/utils/cx";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import type {
  AgentTaskStep,
  BackgroundTaskItem,
  PhaseGroup,
  SessionRunGraph,
} from "@/features/chat/components/agent-task-steps";
import { LiveElapsed } from "@/features/chat/components/LiveElapsed";
import { shortTaskTitle } from "@/features/chat/components/agent-task-steps";

export type SwimlaneFilter = "all" | "running";

export interface SwimlaneViewState {
  filter?: SwimlaneFilter;
  scrollTop?: number;
  detailScrollTop?: number;
}

export interface SwimlaneNodeSelection {
  lane: "main" | "subagent" | "background";
  key: string;
  title: string;
  badge?: string;
  state: "active" | "complete" | "pending" | "failed";
  startedAtMs?: number;
  endedAtMs?: number;
  instruction?: string;
  output?: string;
  stderr?: string;
  phase?: PhaseGroup;
  activity?: AgentTaskStep["activity"];
  nativeTaskId?: string;
}

interface LaneLink {
  id: string;
  source: string;
  target: string;
  vertical?: boolean;
}

interface SvgEdge {
  id: string;
  d: string;
  target: string;
}

const ASTROID_PATH =
  "M12 2.25 C12.45 8.15 15.85 11.55 21.75 12 C15.85 12.45 12.45 15.85 12 21.75 C11.55 15.85 8.15 12.45 2.25 12 C8.15 11.55 11.55 8.15 12 2.25 Z";

function StarNodeGlyph({ state, accent }: {
  state: SwimlaneNodeSelection["state"];
  accent: "neutral" | "accent" | "teal";
}) {
  const active = state === "active";
  const tone = state === "failed" ? "text-text-error-primary"
    : accent === "accent" ? "text-accent-600 dark:text-accent-400"
    : accent === "teal" ? "text-emerald-600 dark:text-emerald-400"
    : active ? "text-text-primary" : "text-foreground-icon-secondary";
  return (
    <span data-swimlane-star className="flex size-5 shrink-0 items-center justify-center">
      <svg viewBox="0 0 24 24" className={cx("size-4", tone,
        active && "animate-swimlane-star-breath motion-reduce:animate-none",
      )} fill="currentColor" aria-hidden>
        <path d={ASTROID_PATH} />
      </svg>
    </span>
  );
}

function NodeElapsed({
  state,
  startedAtMs,
  endedAtMs,
}: Pick<SwimlaneNodeSelection, "state" | "startedAtMs" | "endedAtMs">) {
  if (state === "pending") return "--";
  if (startedAtMs === undefined) return state === "active" ? "…" : "✓";
  return <LiveElapsed startedAtMs={startedAtMs} endedAtMs={endedAtMs} active={state === "active"} />;
}

const LaneNodeItem = memo(function LaneNodeItem({
  nodeId,
  title,
  state,
  startedAtMs,
  endedAtMs,
  selected,
  accent,
  onSelect,
  registerRef,
}: {
  nodeId: string;
  title: string;
  state: "active" | "complete" | "pending" | "failed";
  startedAtMs?: number;
  endedAtMs?: number;
  selected: boolean;
  accent: "neutral" | "accent" | "teal";
  onSelect: (key: string | null) => void;
  registerRef: (id: string, el: HTMLButtonElement | null) => void;
}) {
  const nodeRef = useCallback((el: HTMLButtonElement | null) => registerRef(nodeId, el), [registerRef, nodeId]);
  const activeDotTone =
    accent === "accent"
      ? "bg-accent-600 dark:bg-accent-400"
      : accent === "teal"
        ? "bg-emerald-600 dark:bg-emerald-400"
        : "bg-text-primary";

  return (
    <button
      ref={nodeRef}
      type="button"
      data-swimlane-node={nodeId}
      aria-pressed={selected}
      onClick={() => onSelect(selected ? null : nodeId)}
      className={cx(
        "group relative z-10 flex w-full min-w-0 cursor-pointer flex-col gap-1 rounded-md px-1.5 py-1 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring",
        selected
          ? "bg-background-secondary-default ring-1 ring-inset ring-border-button-hover"
          : "hover:bg-background-secondary-default/70",
        state === "pending" && !selected && "opacity-75 hover:opacity-100",
      )}
    >
      <div className="flex items-center gap-1.5">
        <StarNodeGlyph state={state} accent={accent} />
        <span
          className={cx(
            "shrink-0 whitespace-nowrap font-mono text-[12px] leading-none tabular-nums",
            state === "active"
              ? "font-medium text-text-primary"
              : state === "complete"
                ? "text-text-secondary"
                : state === "failed"
                  ? "font-medium text-text-error-primary"
                  : "text-text-tertiary",
          )}
        >
          <NodeElapsed state={state} startedAtMs={startedAtMs} endedAtMs={endedAtMs} />
        </span>
        {state === "complete" && (
          <Check className="size-3 shrink-0 text-emerald-600 dark:text-emerald-400" strokeWidth={2.25} aria-hidden />
        )}
        {state === "active" && (
          <span
            aria-hidden
            className={cx("size-1.5 shrink-0 rounded-full animate-swimlane-star-breath motion-reduce:animate-none", activeDotTone)}
          />
        )}
        {state === "failed" && (
          <AlertCircle className="size-3 shrink-0 text-rose-600 dark:text-rose-400" aria-hidden />
        )}
      </div>
      <span
        className={cx(
          "truncate pl-0.5 text-caption-1-medium leading-snug",
          state === "pending" ? "text-text-tertiary" : "text-text-primary",
        )}
        title={title}
      >
        {title}
      </span>
    </button>
  );
});

function phaseTitle(phase: PhaseGroup, t: TFunction): string {
  if (phase.kind === "edit" && phase.steps.length > 1) {
    return t("subagents.phaseEdits", { count: phase.steps.length });
  }
  return phase.title ?? t(`subagents.mainStep.${phase.label}`);
}

function buildSelection(
  graph: SessionRunGraph,
  selectedKey: string | null,
  t: TFunction,
): SwimlaneNodeSelection | null {
  if (!selectedKey) return null;
  const main = graph.phases.find((phase) => phase.key === selectedKey || phase.steps.some((step) => step.key === selectedKey));
  if (main) {
    return {
      lane: "main",
      key: main.key,
      title: phaseTitle(main, t),
      state: main.state,
      startedAtMs: main.startedAtMs,
      endedAtMs: main.endedAtMs,
      phase: main,
    };
  }
  const sub = graph.subagents.find((s) => s.key === selectedKey);
  if (sub) {
    return {
      lane: "subagent",
      key: sub.key,
      title: shortTaskTitle(sub.label),
      badge: sub.subagentType,
      state: sub.state,
      startedAtMs: sub.startedAtMs,
      endedAtMs: sub.endedAtMs,
      instruction: sub.detail ?? sub.label,
      output: sub.result,
      activity: sub.activity,
      nativeTaskId: sub.nativeTaskId,
    };
  }
  const bg = graph.backgroundTasks.find((b) => b.key === selectedKey);
  if (bg) {
    return {
      lane: "background",
      key: bg.key,
      title: bg.label ?? t(`subagents.mainStep.${bg.operation}`),
      badge: bg.taskType,
      state: bg.state,
      startedAtMs: bg.startedAtMs,
      endedAtMs: bg.endedAtMs,
      instruction: bg.command ?? bg.label,
      nativeTaskId: bg.nativeTaskId,
      output: bg.output,
      stderr: bg.stderr,
    };
  }
  return null;
}

export const SwimlaneCanvas = memo(function SwimlaneCanvas({
  graph,
  selectedKey,
  onSelectKey,
  onStopTask,
  readTaskOutput,
  onOpenChanges,
  overlayDetails = false,
  compact = false,
  viewState,
}: {
  graph: SessionRunGraph;
  selectedKey: string | null;
  onSelectKey: (key: string | null) => void;
  onStopTask?: (nativeTaskId?: string) => Promise<boolean>;
  readTaskOutput?: (taskId: string) => Promise<string | undefined>;
  onOpenChanges?: (path?: string) => void;
  overlayDetails?: boolean;
  compact?: boolean;
  viewState?: SwimlaneViewState;
}) {
  const { t } = useTranslation();
  const reduceMotion = useReducedMotion();
  const [filter, setFilter] = useState<SwimlaneFilter>(() => viewState?.filter ?? "all");
  const [persistentKey, setPersistentKey] = useState<string>();
  const [logs, setLogs] = useState<{ key: string; output: string }>();
  const [stopState, setStopState] = useState<{ key: string; status: "pending" | "sent" | "failed" }>();
  const scrollRef = useCallback((el: HTMLDivElement | null) => {
    if (el && viewState?.scrollTop) el.scrollTop = viewState.scrollTop;
  }, [viewState]);
  const detailRef = useCallback((el: HTMLDivElement | null) => {
    if (el && viewState?.detailScrollTop) el.scrollTop = viewState.detailScrollTop;
  }, [viewState]);

  const visibleMain = useMemo(
    () => filter === "running" ? graph.phases.filter((phase) => phase.state === "active") : graph.phases,
    [graph.phases, filter],
  );
  const visibleSubs: AgentTaskStep[] = useMemo(
    () =>
      filter === "running"
        ? graph.subagents.filter((s) => s.state === "active")
        : graph.subagents,
    [graph.subagents, filter],
  );
  const visibleBg: BackgroundTaskItem[] = useMemo(
    () => graph.backgroundTasks.filter((task) =>
      !(task.isPersistent && task.state === "active") && (filter === "all" || task.state === "active")),
    [graph.backgroundTasks, filter],
  );

  const hasSubCol = visibleSubs.length > 0;
  const hasBgCol = visibleBg.length > 0;
  const columns = useMemo(() => {
    const cols: Array<"main" | "subagent" | "background"> = ["main"];
    if (hasSubCol) cols.push("subagent");
    if (hasBgCol) cols.push("background");
    return cols;
  }, [hasSubCol, hasBgCol]);

  const canvasRef = useRef<HTMLDivElement>(null);
  const nodeRefs = useRef(new Map<string, HTMLButtonElement>());
  const registerNodeRef = useCallback((id: string, el: HTMLButtonElement | null) => {
    if (el) nodeRefs.current.set(id, el);
    else nodeRefs.current.delete(id);
  }, []);

  const activeKeys = useMemo(() => new Set([
    ...visibleMain.filter((step) => step.state === "active").map((step) => step.key),
    ...visibleSubs.filter((step) => step.state === "active").map((step) => step.key),
    ...visibleBg.filter((step) => step.state === "active").map((step) => step.key),
  ]), [visibleMain, visibleSubs, visibleBg]);
  // Geometry depends on ordered endpoints, not the graph's content or styling.
  const topology = useMemo(() => {
    const links: LaneLink[] = [];
    for (const lane of [visibleMain, visibleBg]) {
      for (let i = 1; i < lane.length; i++) {
        const source = lane[i - 1].key;
        const target = lane[i].key;
        links.push({ id: `v:${source}->${target}`, source, target, vertical: true });
      }
    }
    const phaseBefore = (seq: number | undefined) => seq === undefined ? visibleMain.at(-1)
      : visibleMain.findLast((phase) => phase.steps[0].seq <= seq);
    for (const sub of visibleSubs) {
      const source = phaseBefore(sub.sourceSeq);
      if (source) links.push({ id: `m->s:${sub.key}`, source: source.key, target: sub.key });
    }
    for (const task of visibleBg) {
      const source = phaseBefore(task.seq);
      if (source) links.push({ id: `m->b:${task.key}`, source: source.key, target: task.key });
    }
    return JSON.stringify([columns.length, links]);
  }, [visibleMain, visibleSubs, visibleBg, columns.length]);

  const [geometry, setGeometry] = useState<{ topology: string; edges: SvgEdge[] }>();
  useLayoutEffect(() => {
    const root = canvasRef.current;
    if (!root) return;
    const [, links] = JSON.parse(topology) as [number, LaneLink[]];
    if (!links.length) return;

    let frame: number | undefined;
    let lastWidth: number | undefined;
    let lastHeight: number | undefined;
    const computeEdges = () => {
      frame = undefined;
      const rootRect = root.getBoundingClientRect();
      if (rootRect.width === 0) return;
      lastWidth = rootRect.width;
      lastHeight = rootRect.height;

      // Read each endpoint once before publishing any DOM updates.
      const rects = new Map<string, { node: DOMRect; star: DOMRect }>();
      const rectOf = (id: string) => {
        const cached = rects.get(id);
        if (cached) return cached;
        const el = nodeRefs.current.get(id);
        if (!el) return;
        const node = el.getBoundingClientRect();
        const rect = { node, star: el.querySelector("[data-swimlane-star]")?.getBoundingClientRect() ?? node };
        rects.set(id, rect);
        return rect;
      };

      const edges: SvgEdge[] = [];
      for (const link of links) {
        const a = rectOf(link.source);
        const b = rectOf(link.target);
        if (!a || !b) continue;
        let d: string;
        if (link.vertical) {
          const x = a.star.left - rootRect.left + a.star.width / 2;
          const y1 = a.node.bottom - rootRect.top + 3;
          const y2 = b.star.top - rootRect.top - 4;
          if (y2 <= y1 + 2) continue;
          d = `M ${x} ${y1} L ${x} ${y2}`;
        } else {
          const x1 = a.node.right - rootRect.left + 2;
          const y1 = a.star.top - rootRect.top + a.star.height / 2;
          const x2 = b.node.left - rootRect.left - 5;
          const y2 = b.star.top - rootRect.top + b.star.height / 2;
          const dx = Math.max(16, (x2 - x1) * 0.55);
          d = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
        }
        edges.push({ id: link.id, target: link.target, d });
      }
      setGeometry({ topology, edges });
    };
    const schedule = () => {
      frame ??= requestAnimationFrame(computeEdges);
    };
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(([entry]) => {
      const { width, height } = entry.contentRect;
      if (width === lastWidth && height === lastHeight) return;
      lastWidth = width;
      lastHeight = height;
      schedule();
    });
    observer?.observe(root);
    schedule();
    return () => {
      observer?.disconnect();
      if (frame !== undefined) cancelAnimationFrame(frame);
    };
  }, [topology]);

  const selected = useMemo(() => buildSelection(graph, selectedKey, t), [graph, selectedKey, t]);
  const hiddenSelection = filter === "running" && selected && selected.state !== "active";
  useLayoutEffect(() => {
    if (hiddenSelection) {
      if (viewState) viewState.filter = "all";
      setFilter("all");
    }
  }, [hiddenSelection, viewState]);
  const edges = geometry?.topology === topology ? geometry.edges : [];
  const pinnedPersistent = graph.persistentTasks.find((task) => task.key === persistentKey) ?? graph.persistentTasks[0];
  const selectNode = (key: string | null) => {
    if (viewState) viewState.detailScrollTop = 0;
    onSelectKey(selected?.key === key ? null : key);
  };
  const closeDrawer = () => {
    if (selected) nodeRefs.current.get(selected.key)?.focus({ preventScroll: true });
    onSelectKey(null);
  };
  const logTaskId = selected?.lane === "background" && selected.state === "active" ? selected.nativeTaskId : undefined;
  const logKey = selected?.key;
  useEffect(() => {
    if (!readTaskOutput || !logTaskId || !logKey) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const refresh = async () => {
      try {
        const output = await readTaskOutput(logTaskId);
        if (cancelled) return;
        if (output !== undefined) {
          setLogs((old) => old?.key === logKey && old.output === output ? old : { key: logKey, output });
        }
        timer = setTimeout(() => void refresh(), 1000);
      } catch {
        // The transport may have ended between ticks. Keep the last output.
      }
    };
    void refresh();
    return () => { cancelled = true; clearTimeout(timer); };
  }, [logKey, logTaskId, readTaskOutput]);

  const stopTask = async (key: string, nativeTaskId?: string) => {
    if (!onStopTask || stopState?.status === "pending") return;
    setStopState({ key, status: "pending" });
    const accepted = await onStopTask(nativeTaskId).catch(() => false);
    setStopState({ key, status: accepted ? "sent" : "failed" });
  };
  const stopButton = (key: string, nativeTaskId?: string) => onStopTask && (
    <button
      type="button"
      title={t(nativeTaskId ? "subagents.stopAction" : "subagents.stopScope")}
      disabled={stopState?.status === "pending" || (stopState?.key === key && stopState.status === "sent")}
      onClick={() => void stopTask(key, nativeTaskId)}
      className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded px-1.5 py-0.5 text-caption-2-medium text-text-error-primary hover:bg-background-tertiary-error disabled:opacity-50"
    >
      <span aria-hidden>■</span>{t(nativeTaskId ? "subagents.stopAction" : "subagents.stopSessionAction")}
    </button>
  );

  return (
    <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* Top summary + filter segmented control */}
      <div className="flex items-center justify-end gap-2 border-b border-separator-border px-3 py-2">
        <div
          role="tablist"
          aria-label={t("subagents.filterLabel")}
          className="inline-flex rounded-lg border border-separator-border bg-background-secondary-default p-0.5"
        >
          {(["all", "running"] as const).map((mode) => {
            const isActive = filter === mode;
            return (
              <button
                key={mode}
                type="button"
                role="tab"
                aria-selected={isActive}
                onClick={() => {
                  if (viewState) viewState.filter = mode;
                  setFilter(mode);
                  if (mode === "running" && selected?.state !== "active") onSelectKey(null);
                }}
                className={cx(
                  "cursor-pointer rounded-md px-2 py-0.5 text-caption-2-medium transition-colors",
                  isActive
                    ? "bg-background-primary-default text-text-primary shadow-card"
                    : "text-text-tertiary hover:text-text-secondary",
                )}
              >
                {t(mode === "all" ? "subagents.filterAll" : "subagents.filterRunning")}
              </button>
            );
          })}
        </div>
      </div>

      {/* Pinned persistent background bar */}
      {pinnedPersistent && (
        <div
          data-testid="swimlane-persistent-bar"
          className="flex items-center gap-2 border-b border-amber-500/20 bg-amber-500/[0.06] px-3 py-1.5 text-caption-1-medium dark:bg-amber-400/[0.08]"
        >
          <Pin className="size-3.5 shrink-0 text-amber-600 dark:text-amber-400" aria-hidden />
          <span className="shrink-0 text-text-secondary">{t("subagents.persistentPrefix")}</span>
          {graph.persistentTasks.length > 1 ? (
            <select aria-label={t("subagents.persistentPrefix")} value={pinnedPersistent.key}
              className="min-w-0 flex-1 truncate bg-transparent text-text-primary"
              onChange={(event) => setPersistentKey(event.currentTarget.value)}
            >
              {graph.persistentTasks.map((task) => <option key={task.key} value={task.key}>{task.label ?? t(`subagents.mainStep.${task.operation}`)}</option>)}
            </select>
          ) : <span className="min-w-0 flex-1 truncate text-text-primary">{pinnedPersistent.label ?? t(`subagents.mainStep.${pinnedPersistent.operation}`)}</span>}
          {pinnedPersistent.startedAtMs !== undefined && (
            <span className="shrink-0 font-mono tabular-nums text-text-tertiary">
              <LiveElapsed startedAtMs={pinnedPersistent.startedAtMs} active />
            </span>
          )}
          <button
            type="button"
            onClick={() => selectNode(pinnedPersistent.key)}
            className="shrink-0 cursor-pointer rounded px-1.5 py-0.5 text-caption-2-medium text-text-secondary hover:bg-background-tertiary-hover hover:text-text-primary"
          >
            {t("subagents.logsAction")}
          </button>
          {selected?.key !== pinnedPersistent.key && stopButton(pinnedPersistent.key, pinnedPersistent.nativeTaskId)}
        </div>
      )}

      <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
      <div
        ref={scrollRef}
        onScroll={(event) => {
          if (viewState) viewState.scrollTop = event.currentTarget.scrollTop;
        }}
        data-testid="swimlane-track"
        className={cx(
          "min-h-0 flex-1 overflow-y-auto [scrollbar-gutter:stable]",
          compact ? "px-3 py-3" : "p-5",
          overlayDetails && "absolute inset-x-0 top-0 bottom-0 transition-[bottom] duration-[180ms] ease-out motion-reduce:transition-none",
          overlayDetails && selected && "bottom-[40%]",
        )}
      >
        <div ref={canvasRef} className="relative min-h-[120px]">
          <svg
            aria-hidden
            className="pointer-events-none absolute inset-0 h-full w-full overflow-visible"
          >
            {edges.map((edge) => {
              const active = activeKeys.has(edge.target);
              return (
                <path
                  key={edge.id}
                  d={edge.d}
                  fill="none"
                  stroke={active ? "var(--color-accent-400)" : "var(--color-separator-border)"}
                  strokeWidth={active ? 1.35 : 1.15}
                  strokeDasharray={active ? "4 4" : undefined}
                  strokeLinecap="round"
                  className={active ? "animate-swimlane-edge-flow motion-reduce:animate-none" : undefined}
                />
              );
            })}
          </svg>

          <div
            className={cx(
              "relative grid items-start",
              compact && columns.length === 3 ? "gap-x-4" : "gap-x-6",
              columns.length === 3
                ? "grid-cols-3"
                : columns.length === 2
                  ? "grid-cols-2"
                  : "grid-cols-1",
            )}
          >
            {columns.includes("main") && (
              <div className="flex min-w-0 flex-col gap-2.5">
                <div className="flex items-center gap-1.5 px-1.5 text-caption-1-medium text-text-secondary">
                  <span className="size-1.5 rounded-full bg-foreground-icon-tertiary" />
                  <span className="truncate">{t("subagents.laneMain")}</span>
                </div>
                <div className="flex flex-col gap-y-5">
                  {visibleMain.map((step) => (
                    <LaneNodeItem
                      key={step.key}
                      nodeId={step.key}
                      title={phaseTitle(step, t)}
                      state={step.state}
                      startedAtMs={step.startedAtMs}
                      endedAtMs={step.endedAtMs}
                      selected={selected?.key === step.key}
                      accent="neutral"
                      onSelect={selectNode}
                      registerRef={registerNodeRef}
                    />
                  ))}
                </div>
              </div>
            )}

            {columns.includes("subagent") && (
              <div className="flex min-w-0 flex-col gap-2.5">
                <div className="flex items-center gap-1.5 px-1.5 text-caption-1-medium text-text-secondary">
                  <span className="size-1.5 rounded-full bg-accent-500" />
                  <span className="truncate">{t("subagents.laneSubagents")}</span>
                </div>
                <div className="flex flex-col gap-y-5">
                  {visibleSubs.map((sub) => (
                    <LaneNodeItem
                      key={sub.key}
                      nodeId={sub.key}
                      title={shortTaskTitle(sub.label)}
                      state={sub.state}
                      startedAtMs={sub.startedAtMs}
                      endedAtMs={sub.endedAtMs}
                      selected={selectedKey === sub.key}
                      accent="accent"
                      onSelect={selectNode}
                      registerRef={registerNodeRef}
                    />
                  ))}
                </div>
              </div>
            )}

            {columns.includes("background") && (
              <div className="flex min-w-0 flex-col gap-2.5">
                <div className="flex items-center gap-1.5 px-1.5 text-caption-1-medium text-text-secondary">
                  <span className="size-1.5 rounded-full bg-emerald-500" />
                  <span className="truncate">{t("subagents.laneBackground")}</span>
                </div>
                <div className="flex flex-col gap-y-5">
                  {visibleBg.map((task) => (
                    <LaneNodeItem
                      key={task.key}
                      nodeId={task.key}
                      title={task.label ?? t(`subagents.mainStep.${task.operation}`)}
                      state={task.state}
                      startedAtMs={task.startedAtMs}
                      endedAtMs={task.endedAtMs}
                      selected={selectedKey === task.key}
                      accent="teal"
                      onSelect={selectNode}
                      registerRef={registerNodeRef}
                    />
                  ))}
                </div>
              </div>
            )}
          </div>
        </div>
      </div>

      <AnimatePresence initial={false}>
      {selected && (
        <motion.aside
          key="swimlane-inspector"
          initial={overlayDetails && !reduceMotion ? { y: "100%" } : false}
          animate={{ y: 0 }}
          exit={overlayDetails && !reduceMotion ? { y: "100%" } : undefined}
          transition={{ duration: reduceMotion || !overlayDetails ? 0 : 0.18, ease: "easeOut" }}
          role="region"
          aria-label={selected.title}
          onKeyDown={(event) => {
            if (event.key !== "Escape") return;
            event.stopPropagation();
            closeDrawer();
          }}
          data-testid="swimlane-node-detail"
          className={cx(
            "z-10 flex min-h-0 flex-col border-t border-separator-border bg-background-primary-default",
            overlayDetails
              ? "absolute inset-x-0 bottom-0 h-[40%]"
              : "max-h-64",
          )}
        >
          <div className="flex shrink-0 items-center justify-between gap-2 border-b border-separator-border px-3 py-2">
            <div className="flex min-w-0 items-center gap-2">
              {selected.lane === "background" && <Terminal className="size-3.5 shrink-0 text-foreground-icon-secondary" aria-hidden />}
              <span className="truncate text-body-2-medium text-text-primary">{selected.title}</span>
              <span className="shrink-0 font-mono text-caption-2-regular tabular-nums text-text-tertiary">
                <NodeElapsed state={selected.state} startedAtMs={selected.startedAtMs} endedAtMs={selected.endedAtMs} />
              </span>
            </div>
            <div className="flex shrink-0 items-center gap-1">
              {selected.lane !== "main" && selected.state === "active" && stopButton(selected.key, selected.nativeTaskId)}
              <button type="button" aria-label={t("common.close")} onClick={closeDrawer}
                className="grid size-5 cursor-pointer place-items-center rounded text-foreground-icon-tertiary hover:bg-background-tertiary-hover hover:text-text-primary"
              ><X className="size-3.5" aria-hidden /></button>
            </div>
          </div>
          <div ref={detailRef} key={selected.key} className="min-h-0 flex-1 space-y-2 overflow-y-auto overscroll-contain p-3"
            onScroll={(event) => { if (viewState) viewState.detailScrollTop = event.currentTarget.scrollTop; }}
          >
            {stopState?.key === selected.key && stopState.status !== "pending" && (
              <p role="status" className={cx("text-caption-1-regular", stopState.status === "failed" && "text-text-error-primary")}>
                {t(stopState.status === "failed" ? "subagents.stopUnavailable" : "subagents.stopRequested")}
              </p>
            )}
            {selected.phase ? (
              <ol className="space-y-1.5" data-testid="swimlane-phase-steps">
                {selected.phase.steps.map((step) => (
                  <li key={step.key} className="rounded-md border border-separator-border px-2 py-1.5">
                    <div className="flex min-w-0 items-center gap-2 text-caption-1-medium">
                      <span className="shrink-0 text-text-secondary">{step.tool}</span>
                      <span className="min-w-0 flex-1 truncate text-text-primary" title={step.target}>{step.target}</span>
                      <span className={cx("shrink-0 font-mono tabular-nums", step.state === "failed" ? "text-text-error-primary" : "text-text-tertiary")}>
                        <NodeElapsed state={step.state} startedAtMs={step.startedAtMs} endedAtMs={step.endedAtMs} />
                      </span>
                    </div>
                    {step.kind === "edit" && onOpenChanges && (
                      <button type="button" className="cursor-pointer text-caption-2-medium text-text-secondary underline underline-offset-2 hover:text-text-primary"
                        onClick={() => onOpenChanges(step.editPath)}
                      >{t("chat.runOpenChanges")}</button>
                    )}
                    {(step.detail || step.result) && (
                      <details open={selected.phase!.steps.length === 1 || undefined}>
                        <summary className="cursor-pointer text-caption-2-medium text-text-tertiary">{t("subagents.operationDetails")}</summary>
                        <LogBlock text={step.detail} label={t("subagents.detailInstruction")} />
                        <LogBlock text={step.result} label={t("subagents.detailResult")} />
                      </details>
                    )}
                  </li>
                ))}
              </ol>
            ) : (
              <>
                <LogBlock text={selected.instruction} label={t(selected.lane === "background" ? "subagents.detailCommand" : "subagents.detailInstruction")} />
                {selected.lane === "subagent" && (
                  <div className="text-caption-1-regular text-text-secondary">
                    <p>{t("subagents.taskState", { status: t(selected.state === "active" ? "chat.agentStatusRunning" : "chat.agentStatusDone") })}</p>
                    {selected.activity?.length ? (
                      <ul className="list-disc space-y-0.5 pl-4" data-testid="swimlane-agent-steps">
                        {selected.activity.map((step, index) => <li key={index}>{step.label}{step.status && ` · ${step.status}`}</li>)}
                      </ul>
                    ) : null}
                  </div>
                )}
                <LogBlock
                  text={logs?.key === selected.key ? logs.output || selected.output : selected.output}
                  label={t(selected.lane === "background" ? (selected.stderr ? "subagents.stdout" : "subagents.commandOutput") : "subagents.detailResult")}
                />
                <LogBlock text={selected.stderr} label={t("subagents.stderr")} />
              </>
            )}
          </div>
        </motion.aside>
      )}
      </AnimatePresence>
      </div>
    </div>
  );
});

function LogBlock({ text, label }: { text?: string; label: string }) {
  if (!text) return null;
  return (
    <div className="my-1 flex flex-col gap-1">
      <span className="text-caption-2-medium text-text-tertiary">{label}</span>
      <pre className="max-h-36 overflow-y-auto rounded-md bg-background-secondary-default px-2 py-1.5 text-caption-1-regular whitespace-pre-wrap [overflow-wrap:anywhere] text-text-secondary select-text">{text}</pre>
    </div>
  );
}

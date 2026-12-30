"use client";

import { memo, useCallback, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import Pin from "lucide-react/dist/esm/icons/pin";
import { cx } from "@/utils/cx";
import { shortTaskTitle, type SessionRunGraph } from "@/features/chat/components/agent-task-steps";
import { LiveElapsed } from "@/features/chat/components/LiveElapsed";
import { ModelBadge } from "./ModelBadge";
import { SwimlaneStatusIcon } from "./SwimlaneStatusIcon";
import { SwimlaneStopButton, taskControlKey, type SwimlaneTaskStop } from "./SwimlaneTaskStop";
import { phaseTitle, type SwimlaneNode, type SwimlaneViewState } from "./swimlane-node";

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
  state: SwimlaneNode["state"];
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

const LaneNodeItem = memo(function LaneNodeItem({
  nodeId,
  title,
  state,
  startedAtMs,
  endedAtMs,
  model,
  stepCount,
  selected,
  accent,
  onSelect,
  registerRef,
}: {
  nodeId: string;
  title: string;
  state: SwimlaneNode["state"];
  startedAtMs?: number;
  endedAtMs?: number;
  model?: string;
  stepCount?: number;
  selected: boolean;
  accent: "neutral" | "accent" | "teal";
  onSelect: (key: string | null) => void;
  registerRef: (id: string, el: HTMLButtonElement | null) => void;
}) {
  const { t } = useTranslation();
  const nodeRef = useCallback((el: HTMLButtonElement | null) => registerRef(nodeId, el), [registerRef, nodeId]);

  return (
    <button
      ref={nodeRef}
      type="button"
      data-swimlane-node={nodeId}
      aria-pressed={selected}
      onClick={() => onSelect(selected ? null : nodeId)}
      className={cx(
        "relative z-10 flex w-full min-w-0 cursor-pointer flex-col gap-1 rounded-lg border border-transparent px-1.5 py-1.5 text-left outline-none transition-colors focus-visible:ring-2 focus-visible:ring-border-focus-ring motion-reduce:transition-none",
        accent === "accent" && state === "active" && !selected && "border-accent-400/55 bg-background-primary-default shadow-xs",
        accent === "accent" && state !== "active" && "border-separator-border bg-background-secondary-default/55",
        selected
          ? "border-border-button-hover bg-background-secondary-default"
          : "hover:bg-background-secondary-hover",
      )}
    >
      <div className="flex min-w-0 items-center gap-1">
        <StarNodeGlyph state={state} accent={accent} />
        <SwimlaneStatusIcon state={state} />
        <span className={state === "paused" || state === "stopped" ? "text-caption-2-medium text-text-tertiary" : "sr-only"}>{t(`subagents.status.${state}`)}</span>
        {startedAtMs !== undefined && (endedAtMs !== undefined || state === "active") && (
          <span className="truncate text-caption-2-medium tabular-nums text-text-tertiary">
            <LiveElapsed startedAtMs={startedAtMs} endedAtMs={endedAtMs} active={state === "active"} clock />
          </span>
        )}
      </div>
      <span className="w-full truncate text-caption-1-medium text-text-primary" title={title}>{title}</span>
      {(model || stepCount !== undefined) && (
        <div className="flex min-w-0 max-w-full flex-wrap items-center gap-x-1.5 gap-y-1">
          {model && <ModelBadge model={model} />}
          {stepCount !== undefined && (
            <span className="shrink-0 text-caption-2-regular tabular-nums text-text-tertiary">
              {t("subagents.stepCount", { count: stepCount })}
            </span>
          )}
        </div>
      )}
    </button>
  );
});

export const SwimlaneCanvas = memo(function SwimlaneCanvas({
  graph,
  selected,
  onSelectKey,
  stop,
  summary,
  compact = false,
  viewState,
}: {
  graph: SessionRunGraph;
  selected: SwimlaneNode | null;
  onSelectKey: (key: string | null) => void;
  stop?: SwimlaneTaskStop;
  summary?: ReactNode;
  compact?: boolean;
  viewState: SwimlaneViewState;
}) {
  const { t } = useTranslation();
  const [filter, setFilter] = useState(() => viewState.filter ?? "all");
  const [persistentKey, setPersistentKey] = useState<string>();
  const scrollRef = useCallback((el: HTMLDivElement | null) => {
    if (el && viewState.scrollTop) el.scrollTop = viewState.scrollTop;
  }, [viewState]);

  const visibleMain = useMemo(
    () => filter === "running" ? graph.phases.filter((phase) => phase.state === "active") : graph.phases,
    [graph.phases, filter],
  );
  const visibleSubs = useMemo(
    () =>
      filter === "running"
        ? graph.subagents.filter((s) => s.state === "active")
        : graph.subagents,
    [graph.subagents, filter],
  );
  const visibleBg = useMemo(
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
          const span = Math.max(4, x2 - x1);
          const dx = Math.min(28, span * 0.5);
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

  const hiddenSelection = filter === "running" && selected && selected.state !== "active";
  useLayoutEffect(() => {
    if (hiddenSelection) {
      viewState.filter = "all";
      setFilter("all");
    }
  }, [hiddenSelection, viewState]);
  const edges = geometry?.topology === topology ? geometry.edges : [];
  const pinnedPersistent = graph.persistentTasks.find((task) => task.key === persistentKey) ?? graph.persistentTasks[0];
  const pinnedStopKey = pinnedPersistent && taskControlKey(
    pinnedPersistent.key,
    pinnedPersistent.nativeTaskId,
    pinnedPersistent.nativeTaskRunId,
    pinnedPersistent.toolCallId,
  );
  const pinnedStopFailed = !!stop && pinnedStopKey !== undefined && stop.state?.key === pinnedStopKey && stop.state.status === "failed";
  const selectNode = useCallback((key: string | null) => {
    onSelectKey(selected?.key === key ? null : key);
  }, [onSelectKey, selected?.key]);

  return (
    <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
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
                  viewState.filter = mode;
                  setFilter(mode);
                  if (mode === "running" && selected?.state !== "active") onSelectKey(null);
                }}
                className={cx(
                  "min-h-6 cursor-pointer rounded-md px-2 text-caption-2-medium outline-none transition-colors focus-visible:ring-2 focus-visible:ring-border-focus-ring motion-reduce:transition-none",
                  isActive
                    ? "bg-background-primary-default text-text-primary ring-1 ring-inset ring-separator-border"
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
          className="flex items-center gap-2 border-b border-separator-border bg-background-secondary-default px-3 py-1.5 text-caption-1-medium"
        >
          <Pin className="size-3.5 shrink-0 text-text-warning-primary" aria-hidden />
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
            data-swimlane-logs
            aria-expanded={selected?.key === pinnedPersistent.key}
            onClick={() => selectNode(pinnedPersistent.key)}
            className="shrink-0 cursor-pointer rounded px-1.5 py-0.5 text-caption-2-medium text-text-secondary hover:bg-background-tertiary-hover hover:text-text-primary"
          >
            {t("subagents.logsAction")}
          </button>
          {stop && selected?.key !== pinnedPersistent.key && (
            <>
              {pinnedStopFailed && (
                <>
                  <span role="status" className="text-caption-2-regular text-text-error-primary">
                    {t("subagents.stopUnavailable")}
                  </span>
                  <button
                    type="button"
                    aria-label={t("subagents.stopRetry")}
                    title={t("subagents.stopRetry")}
                    disabled={stop.pending}
                    onClick={() => void stop.request(
                      pinnedPersistent.key,
                      pinnedPersistent.nativeTaskId,
                      pinnedPersistent.nativeTaskRunId,
                      false,
                      pinnedPersistent.nativeTaskRunAmbiguous,
                      pinnedPersistent.toolCallId,
                    )}
                    className="shrink-0 cursor-pointer rounded px-1.5 py-0.5 text-caption-2-medium text-text-error-primary underline underline-offset-2 outline-none hover:bg-background-tertiary-error focus-visible:ring-2 focus-visible:ring-border-focus-ring disabled:cursor-default disabled:opacity-50"
                  >
                    {t("subagents.stopRetry")}
                  </button>
                </>
              )}
              <SwimlaneStopButton stop={stop} nodeKey={pinnedPersistent.key} nativeTaskId={pinnedPersistent.nativeTaskId}
                nativeTaskRunId={pinnedPersistent.nativeTaskRunId} nativeTaskRunAmbiguous={pinnedPersistent.nativeTaskRunAmbiguous}
                toolCallId={pinnedPersistent.toolCallId} />
            </>
          )}
        </div>
      )}

      <div
        ref={scrollRef}
        onScroll={(event) => {
          viewState.scrollTop = event.currentTarget.scrollTop;
        }}
        data-testid="swimlane-track"
        className={cx(
          "min-h-0 flex-1 overflow-y-auto [scrollbar-gutter:stable]",
          compact ? "px-3 py-3" : "p-5",
        )}
      >
        {summary}
        {graph.mode !== "idle" && (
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
                compact && columns.length >= 2 ? "gap-x-4" : "gap-x-6",
                columns.length === 3
                  ? "grid-cols-3"
                  : columns.length === 2
                    ? compact && columns[0] === "main"
                      ? "grid-cols-[minmax(0,0.68fr)_minmax(0,1.32fr)]"
                      : "grid-cols-2"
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
                    <span className="min-w-0 truncate">{t("subagents.laneSubagents")}</span>
                    <span className="shrink-0 rounded-full bg-button-ghost-background px-1.5 text-caption-2-medium tabular-nums text-button-ghost-foreground">
                      {visibleSubs.length}
                    </span>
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
                        model={sub.model}
                        stepCount={sub.activity?.length}
                        selected={selected?.key === sub.key}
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
                        selected={selected?.key === task.key}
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
        )}
      </div>
    </div>
  );
});

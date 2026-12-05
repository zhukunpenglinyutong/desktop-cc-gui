"use client";

import { createContext, useCallback, useContext, useEffect, useState } from "react";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { readStoredJson, writeStored } from "@/lib/storage";
import type { AiChatRepo, AiChatThread } from "./sidebar-types";

/**
 * Sidebar session filter by engine (全局，所有工作区共用一份). `engines`
 * empty = every engine shows; `grouped` splits each workspace's thread list
 * into per-engine groups. Persisted so the tree reopens the way it was left.
 */
export interface SessionEngineFilter {
  engines: readonly string[];
  grouped: boolean;
}

export const SESSION_ENGINE_FILTER_KEY = "ccgui-next.sidebarEngineFilter:v1";

const NO_FILTER: SessionEngineFilter = { engines: [], grouped: false };

export function parseSessionEngineFilter(value: unknown): SessionEngineFilter | null {
  if (typeof value !== "object" || value === null) return null;
  const { engines, grouped } = value as Record<string, unknown>;
  return {
    // Deduped: a repeated id would defeat the last-checked-engine lock.
    engines: Array.isArray(engines)
      ? [
          ...new Set(
            engines.filter(
              (engine): engine is string => typeof engine === "string" && engine !== "",
            ),
          ),
        ]
      : [],
    grouped: grouped === true,
  };
}

export function useSessionEngineFilter() {
  const [filter, setFilter] = useState<SessionEngineFilter>(
    () => readStoredJson(SESSION_ENGINE_FILTER_KEY, parseSessionEngineFilter) ?? NO_FILTER,
  );
  // Persist after commit (a replayed updater must not write twice); rewriting
  // the stored value on mount is idempotent.
  useEffect(() => {
    writeStored(SESSION_ENGINE_FILTER_KEY, JSON.stringify(filter));
  }, [filter]);
  const setEngines = useCallback(
    (engines: readonly string[]) => setFilter((prev) => ({ ...prev, engines })),
    [],
  );
  const setGrouped = useCallback(
    (grouped: boolean) => setFilter((prev) => ({ ...prev, grouped })),
    [],
  );
  return { filter, setEngines, setGrouped };
}

/** The tree rows read the filter from context instead of props threaded
 *  through every repo / worktree level. Default = no filter. */
export const SessionEngineFilterContext = createContext<SessionEngineFilter>(NO_FILTER);

export function useSessionEngineFilterView(): SessionEngineFilter {
  return useContext(SessionEngineFilterContext);
}

export function engineDisplayName(engine: string): string {
  return CLI_DISPLAY_NAMES[engine] ?? engine;
}

export function threadMatchesEngines(thread: AiChatThread, engines: readonly string[]): boolean {
  return engines.length === 0 || (thread.engine !== undefined && engines.includes(thread.engine));
}

/** Engines owning at least one session (worktree children included), most
 *  sessions first. A selected engine whose sessions are all gone stays listed
 *  with 0 so it can still be unchecked instead of hiding everything. */
export function engineSessionCounts(
  repos: readonly AiChatRepo[],
  selected: readonly string[],
): { engine: string; count: number }[] {
  const counts = new Map<string, number>(selected.map((engine) => [engine, 0]));
  const visit = (repo: AiChatRepo) => {
    for (const thread of repo.threads) {
      if (thread.engine) counts.set(thread.engine, (counts.get(thread.engine) ?? 0) + 1);
    }
    repo.worktrees?.forEach(visit);
  };
  repos.forEach(visit);
  return [...counts]
    .map(([engine, count]) => ({ engine, count }))
    .sort((a, b) => b.count - a.count);
}

/** Checkbox toggle where "nothing selected" means "all": the first uncheck
 *  keeps every other engine, checking the last missing one returns to "all",
 *  and the last checked engine cannot be unchecked (unchanged result). */
export function toggleFilterEngine(
  selected: readonly string[],
  engine: string,
  available: readonly string[],
): readonly string[] {
  const current = selected.length > 0 ? selected : available;
  if (current.includes(engine)) {
    return current.length === 1 ? selected : current.filter((item) => item !== engine);
  }
  const next = [...current, engine];
  return available.every((item) => next.includes(item)) ? [] : next;
}

/** Threads bucketed by engine, groups ordered by their most recent session
 *  (the input is already newest-first, pinned first). */
export function groupThreadsByEngine(
  threads: readonly AiChatThread[],
): { engine: string; threads: AiChatThread[] }[] {
  const groups = new Map<string, AiChatThread[]>();
  for (const thread of threads) {
    const engine = thread.engine ?? "";
    groups.set(engine, [...(groups.get(engine) ?? []), thread]);
  }
  return [...groups].map(([engine, items]) => ({ engine, threads: items }));
}

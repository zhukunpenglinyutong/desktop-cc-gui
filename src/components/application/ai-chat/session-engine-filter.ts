"use client";

import { createContext, useCallback, useContext, useEffect, useState } from "react";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { readStoredJson, writeStored } from "@/lib/storage";
import type { AiChatRepo, AiChatThread } from "./sidebar-types";

/**
 * Sidebar session filter by engine (全局，所有工作区共用一份). `hidden` lists
 * the engines the user unchecked, empty = every engine shows; an exclusion
 * list, so an engine that gets its first session later shows by default.
 * `grouped` splits each workspace's thread list into per-engine groups.
 * Persisted so the tree reopens the way it was left.
 */
export interface SessionEngineFilter {
  hidden: readonly string[];
  grouped: boolean;
}

export const SESSION_ENGINE_FILTER_KEY = "ccgui-next.sidebarEngineFilter:v2";

const NO_FILTER: SessionEngineFilter = { hidden: [], grouped: false };

export function parseSessionEngineFilter(value: unknown): SessionEngineFilter | null {
  if (typeof value !== "object" || value === null) return null;
  const { hidden, grouped } = value as Record<string, unknown>;
  return {
    // Deduped: a repeated id would defeat the last-checked-engine lock.
    hidden: Array.isArray(hidden)
      ? [
          ...new Set(
            hidden.filter(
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
  const setHidden = useCallback(
    (hidden: readonly string[]) => setFilter((prev) => ({ ...prev, hidden })),
    [],
  );
  const setGrouped = useCallback(
    (grouped: boolean) => setFilter((prev) => ({ ...prev, grouped })),
    [],
  );
  return { filter, setHidden, setGrouped };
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

export function threadMatchesEngines(thread: AiChatThread, hidden: readonly string[]): boolean {
  return thread.engine === undefined || !hidden.includes(thread.engine);
}

/** Engines owning at least one session (worktree children included), most
 *  sessions first, ties by id so toggling never moves a row. A hidden engine
 *  whose sessions are all gone stays listed with 0 so it can be re-checked. */
export function engineSessionCounts(
  repos: readonly AiChatRepo[],
  hidden: readonly string[],
): { engine: string; count: number }[] {
  const counts = new Map<string, number>(hidden.map((engine) => [engine, 0]));
  const visit = (repo: AiChatRepo) => {
    for (const thread of repo.threads) {
      if (thread.engine) counts.set(thread.engine, (counts.get(thread.engine) ?? 0) + 1);
    }
    repo.worktrees?.forEach(visit);
  };
  repos.forEach(visit);
  return [...counts]
    .map(([engine, count]) => ({ engine, count }))
    .sort((a, b) => b.count - a.count || a.engine.localeCompare(b.engine));
}

/** Checkbox toggle over the hidden list: unchecking hides the engine,
 *  checking shows it again, and the last checked engine cannot be unchecked
 *  (unchanged result). */
export function toggleFilterEngine(
  hidden: readonly string[],
  engine: string,
  available: readonly string[],
): readonly string[] {
  if (hidden.includes(engine)) return hidden.filter((item) => item !== engine);
  const shown = available.filter((item) => !hidden.includes(item));
  return shown.length === 1 && shown[0] === engine ? hidden : [...hidden, engine];
}

/** Threads bucketed by engine, groups ordered by their most recent session
 *  (the input is already newest-first, pinned first). */
export function groupThreadsByEngine(
  threads: readonly AiChatThread[],
): { engine: string; threads: AiChatThread[] }[] {
  // Buckets are local to this call; pushing keeps it linear (it now runs on
  // every matching session, not one page).
  const groups = new Map<string, AiChatThread[]>();
  for (const thread of threads) {
    const engine = thread.engine ?? "";
    const bucket = groups.get(engine);
    if (bucket) bucket.push(thread);
    else groups.set(engine, [thread]);
  }
  return [...groups].map(([engine, items]) => ({ engine, threads: items }));
}

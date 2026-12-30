/**
 * Discovery pane data source: repos, repo-hosted discovery, skills.sh search
 * and popular. Online requests fire only while the pane is active and the
 * user asks for them (enter/refresh) — never on settings open.
 */
import { type MutableRefObject, useCallback, useEffect, useRef, useState } from "react";
import { skillsHubApi } from "./api";
import type { DiscoveredSkill, SkillDiscoverResult, SkillRepo, SkillMutationResult, SkillTargetId } from "./types";

export interface SkillDiscoveryStore {
  repos: SkillRepo[];
  reposLoading: boolean;
  discover: DiscoveredSkill[];
  discoverLoading: boolean;
  discoverError: string | null;
  discoverCached: boolean;
  generatedAt: number | null;
  query: string;
  setQuery: (value: string) => void;
  searchResults: DiscoveredSkill[] | null;
  searchLoading: boolean;
  searchError: string | null;
  totalCount: number;
  runSearch: (query: string) => Promise<void>;
  loadPopular: (force?: boolean) => Promise<void>;
  loadDiscover: (force?: boolean) => Promise<void>;
  addRepo: (repo: { owner: string; name: string; branch: string }) => Promise<void>;
  removeRepo: (owner: string, name: string) => Promise<void>;
  install: (skill: DiscoveredSkill, targets: SkillTargetId[]) => Promise<SkillMutationResult>;
  installingKeys: ReadonlySet<string>;
}

function useSkillRepos(mounted: MutableRefObject<boolean>, clearSearch: () => void) {
  const [repos, setRepos] = useState<SkillRepo[]>([]);
  const [reposLoading, setReposLoading] = useState(false);
  const loadRepos = useCallback(async () => {
    setReposLoading(true);
    try {
      const payload = await skillsHubApi.repos();
      if (!mounted.current) return;
      setRepos(payload.repos ?? []);
    } finally {
      if (mounted.current) setReposLoading(false);
    }
  }, [mounted]);

  const addRepo = useCallback(
    async (repo: { owner: string; name: string; branch: string }) => {
      await skillsHubApi.addRepo(repo);
      await loadRepos();
      clearSearch();
    },
    [loadRepos, clearSearch],
  );

  const removeRepo = useCallback(
    async (owner: string, name: string) => {
      await skillsHubApi.removeRepo(owner, name);
      await loadRepos();
    },
    [loadRepos],
  );

  return { repos, reposLoading, loadRepos, addRepo, removeRepo };
}

export type BrowseMode = "popular" | "repos";
type ListSource = "popular" | "discover";
type Page = { data?: SkillDiscoverResult; error?: string };

// Popular, explicit repo scans and searches share a generation, even though
// search results have their own display state.
function useDiscoveryResults(
  mode: BrowseMode,
  mounted: MutableRefObject<boolean>,
  sequence: MutableRefObject<number>,
) {
  // A failed refresh may keep the last good list, but only for the same source.
  const [pages, setPages] = useState<Record<ListSource, Page>>({ popular: {}, discover: {} });
  const page = pages[mode === "popular" ? "popular" : "discover"];
  const [loading, setLoading] = useState<"list" | "search" | null>(null);
  const [searchResults, setSearchResults] = useState<DiscoveredSkill[] | null>(null);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [totalCount, setTotalCount] = useState(0);
  const loadList = useCallback(async (source: ListSource, force?: boolean) => {
    const current = sequence.current + 1;
    sequence.current = current;
    const canCommit = () => mounted.current && sequence.current === current;
    setLoading("list");
    setSearchResults(null);
    setPages((prev) => ({ ...prev, [source]: { data: prev[source].data } }));
    try {
      const payload = await skillsHubApi[source](force);
      if (!canCommit()) return;
      setPages((prev) => ({ ...prev, [source]: { data: payload } }));
    } catch (error) {
      if (!canCommit()) return;
      const message = error instanceof Error ? error.message : String(error);
      setPages((prev) => ({ ...prev, [source]: { ...prev[source], error: message } }));
    } finally {
      setLoading((value) => (canCommit() ? null : value));
    }
  }, [mounted, sequence]);

  const loadPopular = useCallback((force?: boolean) => loadList("popular", force), [loadList]);
  const loadDiscover = useCallback((force?: boolean) => loadList("discover", force), [loadList]);
  const clearSearch = useCallback(() => setSearchResults(null), []);

  const runSearch = useCallback(async (needle: string) => {
    const current = sequence.current + 1;
    sequence.current = current;
    const canCommit = () => mounted.current && sequence.current === current;
    setLoading("search");
    setSearchError(null);
    try {
      const payload = await skillsHubApi.search(needle);
      if (!canCommit()) return;
      setSearchResults(payload.skills ?? []);
      setTotalCount(payload.totalCount ?? 0);
    } catch (error) {
      if (!canCommit()) return;
      setSearchError(error instanceof Error ? error.message : String(error));
      setSearchResults([]);
    } finally {
      setLoading((value) => (canCommit() ? null : value));
    }
  }, [mounted, sequence]);

  return {
    discover: page.data?.skills ?? [],
    discoverLoading: loading === "list",
    discoverError: page.error ?? null,
    discoverCached: page.data?.cached ?? false,
    generatedAt: page.data?.generatedAt ?? null,
    searchResults, searchLoading: loading === "search", searchError, totalCount, runSearch,
    loadPopular, loadDiscover, clearSearch,
  };
}

export function useSkillDiscovery(active: boolean, mode: BrowseMode = "popular"): SkillDiscoveryStore {
  const [query, setQuery] = useState("");
  const [installingKeys, setInstallingKeys] = useState<ReadonlySet<string>>(new Set());

  const sequence = useRef(0);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      sequence.current += 1;
    };
  }, []);

  const { clearSearch, ...results } = useDiscoveryResults(mode, mounted, sequence);
  const { loadRepos, ...repos } = useSkillRepos(mounted, clearSearch);
  const { loadPopular } = results;

  // Repo list + the first popular load happen when the pane opens; the
  // discover tree scan stays explicit ("检查仓库" button) because it hits
  // every configured repo.
  useEffect(() => {
    if (!active) return;
    void loadRepos();
    void loadPopular(false);
  }, [active, loadRepos, loadPopular]);

  const install = useCallback(async (skill: DiscoveredSkill, targets: SkillTargetId[]) => {
    setInstallingKeys((current) => new Set(current).add(skill.key));
    try {
      return await skillsHubApi.install(skill, targets);
    } finally {
      if (mounted.current) setInstallingKeys((current) => {
        const next = new Set(current);
        next.delete(skill.key);
        return next;
      });
    }
  }, []);

  return { ...repos, ...results, query, setQuery, install, installingKeys };
}

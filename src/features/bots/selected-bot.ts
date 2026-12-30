import { useCallback } from "react";
import { create } from "zustand";
import type { BotAvatar } from "@/lib/ipc";
import { readStoredJson, writeStored } from "@/lib/storage";
import { createOwnershipRegistry, type OwnershipLease } from "@/features/chat/store/ownership";
import { avatarFromLegacyIcon } from "./bot-avatar-model";

/**
 * Per-thread pinned bot, persisted across restarts. Draft tabs (no session id
 * yet) use an engine-scoped draft slot; when the engine stamps a native session
 * id, `migrateSelectedBot` moves the entry onto the real key so the selection
 * survives the draft → session transition.
 *
 * The record carries a *frozen* prompt block: assembled the first time the
 * thread sends with this bot and reused for the rest of the session, so a
 * mid-session edit (or another window's edit) can never change the prompt of a
 * conversation already in flight — the same rule the plan applies to
 * `Session.promptSnapshot`. `刷新上下文` clears it to re-assemble.
 */
const STORAGE_KEY = "ccgui-next.selectedBotByThread:v1";
/** v1 key: agent picks. Read once and converted, never written back. */
const LEGACY_STORAGE_KEY = "ccgui-next.selectedAgentByThread:v1";
const DRAFT_SESSION = "draft";
const selections = createOwnershipRegistry();
// Keep the legacy numeric snapshot on the live pick only. An empty slot
// has no retained history; asynchronous callers use watchSelectedBot.
const version = Symbol("selectionVersion");
let nextVersion = 0;

function replaceSelection(key: string) {
  selections.invalidate(key);
  return ++nextVersion;
}

function versioned(bot: SelectedBot, revision: number): SelectedBot {
  return Object.defineProperty({ ...bot }, version, { value: revision });
}

export interface SelectedBot {
  readonly [version]?: number;
  id: string;
  name: string;
  title?: string;
  slug?: string;
  avatar: BotAvatar;
  /** Built-in catalog picks carry no prompt: it resolves at send time. */
  source?: "custom" | "builtIn";
  /** Frozen `## Agent Role and Instructions` block (see the module comment). */
  block?: string;
  /** When `block` was last assembled; the editor shows it as "本次会话的提示词". */
  assembledAt?: number;
}

export function selectedBotKey(root: string, sessionId: string | null, engine?: string): string {
  if (sessionId === null && engine) return `${root}::${DRAFT_SESSION}:${engine}`;
  return `${root}::${sessionId ?? DRAFT_SESSION}`;
}

function validate(value: unknown): Record<string, SelectedBot> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const out: Record<string, SelectedBot> = {};
  for (const [key, entry] of Object.entries(value)) {
    if (!entry || typeof entry !== "object") continue;
    const bot = entry as SelectedBot;
    if (typeof bot.id !== "string" || typeof bot.name !== "string") continue;
    out[key] = {
      ...bot,
      avatar: bot.avatar ?? avatarFromLegacyIcon(null, bot.id),
    };
  }
  return out;
}

/** v1 agent pick → bot pick: the icon string becomes an avatar, and a
 *  custom pick's inline prompt is dropped (the block is re-assembled from the
 *  migrated bot, which now owns that text). */
function convertLegacy(
  value: unknown,
): Record<string, SelectedBot> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const out: Record<string, SelectedBot> = {};
  for (const [key, entry] of Object.entries(value)) {
    if (!entry || typeof entry !== "object") continue;
    const agent = entry as {
      id?: unknown;
      name?: unknown;
      icon?: unknown;
      source?: unknown;
    };
    if (typeof agent.id !== "string" || typeof agent.name !== "string") continue;
    out[key] = {
      id: agent.id,
      name: agent.name,
      avatar: avatarFromLegacyIcon(
        typeof agent.icon === "string" ? agent.icon : null,
        agent.id,
      ),
      source: agent.source === "builtIn" ? "builtIn" : "custom",
    };
  }
  return out;
}

function loadInitial(): Record<string, SelectedBot> {
  const current = readStoredJson(STORAGE_KEY, validate);
  if (current) return current;
  const legacy = readStoredJson(LEGACY_STORAGE_KEY, convertLegacy);
  if (!legacy) return {};
  // One-way: write the converted picks under the new key. The v1 key is left
  // untouched so a downgrade still finds its own data.
  writeStored(STORAGE_KEY, JSON.stringify(legacy));
  return legacy;
}

interface SelectedBotState {
  byThread: Record<string, SelectedBot>;
  select(key: string, bot: SelectedBot): void;
  restore(key: string, bot: SelectedBot): void;
  /** Merge fields into an existing pick (used to freeze the prompt block). */
  patch(key: string, patch: Partial<SelectedBot>): void;
  clear(key: string): void;
  migrate(from: string, to: string): void;
  clearWorkspaceDrafts(root: string): void;
  /** Drop a bot from every thread (a deleted bot must not stay pinned). */
  forgetBot(botId: string): void;
}

function persist(
  byThread: Record<string, SelectedBot>,
): { byThread: Record<string, SelectedBot> } {
  writeStored(STORAGE_KEY, JSON.stringify(byThread));
  return { byThread };
}

const useSelectedBotStore = create<SelectedBotState>((set, get) => ({
  byThread: loadInitial(),
  select: (key, bot) => {
    const pick = versioned({ ...bot, block: undefined }, replaceSelection(key));
    set((s) => persist({ ...s.byThread, [key]: pick }));
  },
  restore: (key, bot) => {
    const pick = versioned(bot, replaceSelection(key));
    set((s) => persist({ ...s.byThread, [key]: pick }));
  },
  patch: (key, patch) =>
    set((s) => {
      const current = s.byThread[key];
      if (!current) return s;
      return persist({ ...s.byThread, [key]: versioned({ ...current, ...patch }, current[version] ?? 0) });
    }),
  clear: (key) =>
    set((s) => {
      replaceSelection(key);
      if (!(key in s.byThread)) return s;
      const next = { ...s.byThread };
      delete next[key];
      return persist(next);
    }),
  migrate: (from, to) =>
    set((s) => {
      const bot = s.byThread[from];
      if (from === to || s.byThread[to]) return s;
      selections.invalidate(from);
      selections.invalidate(to);
      if (!bot) return s;
      const next = { ...s.byThread, [to]: versioned(bot, ++nextVersion) };
      delete next[from];
      return persist(next);
    }),
  clearWorkspaceDrafts: (root) =>
    set((s) => {
      const draft = selectedBotKey(root, null);
      const belongs = (key: string) => key === draft || key.startsWith(draft + ":");
      for (const key of selections.keys()) {
        if (belongs(key)) selections.invalidate(key);
      }
      const keys = Object.keys(s.byThread).filter(belongs);
      if (!keys.length) return s;
      const next = { ...s.byThread };
      for (const key of keys) {
        replaceSelection(key);
        delete next[key];
      }
      return persist(next);
    }),
  forgetBot: (botId) => {
    const { byThread } = get();
    if (!Object.values(byThread).some((bot) => bot.id === botId)) return;
    const next: Record<string, SelectedBot> = {};
    for (const [key, bot] of Object.entries(byThread)) {
      if (bot.id !== botId) next[key] = bot;
      else replaceSelection(key);
    }
    set(persist(next));
  },
}));

/** Hook for the composer pickers: the bot pinned to this thread. */
export function useSelectedBot(root: string, sessionId: string | null, engine?: string) {
  const key = selectedBotKey(root, sessionId, engine);
  const bot = useSelectedBotStore((s) => s.byThread[key] ?? null);
  const selectEntry = useSelectedBotStore((s) => s.select);
  const clearEntry = useSelectedBotStore((s) => s.clear);
  return {
    bot,
    select: useCallback(
      (next: SelectedBot) => selectEntry(key, next),
      [selectEntry, key],
    ),
    clear: useCallback(() => clearEntry(key), [clearEntry, key]),
  };
}

/** Non-hook read for the send path. */
export function getSelectedBot(
  root: string,
  sessionId: string | null,
  engine?: string,
): SelectedBot | null {
  return useSelectedBotStore.getState().byThread[selectedBotKey(root, sessionId, engine)] ?? null;
}

type BotValue = ReturnType<typeof getSelectedBot>;
export type ParkedBot = { read: () => BotValue };

// A parked pick outlives its composer slot. Keep only stamps here, never
// prompts or draft references. Deletion retires the entire bot identity.
const parkedBotStamps = new Map<string, { context: symbol }>();

export function parkSelectedBot(value: BotValue): ParkedBot {
  if (!value) return { read: () => null };
  const identity = parkedBotStamps.get(value.id) ?? { context: Symbol() };
  parkedBotStamps.set(value.id, identity);
  const context = identity.context;
  return {
    read() {
      if (parkedBotStamps.get(value.id) !== identity) return null;
      if (identity.context === context) return value;
      return { ...value, block: undefined, assembledAt: undefined };
    },
  };
}

export function watchSelectedBot(root: string, sessionId: string | null, engine?: string): OwnershipLease {
  return selections.watch(selectedBotKey(root, sessionId, engine));
}

export function selectionLeaseCountForTests(): number {
  return selections.count();
}

/** @deprecated Use watchSelectedBot for ownership, including empty slots. */
export function getSelectedBotSelectionVersion(
  root: string,
  sessionId: string | null,
  engine?: string,
): number {
  const pick = getSelectedBot(root, sessionId, engine);
  return pick ? pick[version] ?? 0 : nextVersion;
}

/** Non-hook select, the write half of getSelectedBot (send path, tests). */
export function selectSelectedBot(
  root: string,
  sessionId: string | null,
  bot: SelectedBot,
  engine?: string,
): void {
  useSelectedBotStore.getState().select(selectedBotKey(root, sessionId, engine), bot);
}

/** Move a saved draft's exact selection, including its frozen prompt. */
export function restoreSelectedBot(root: string, sessionId: string | null, bot: SelectedBot | null, engine?: string): void {
  const store = useSelectedBotStore.getState();
  const key = selectedBotKey(root, sessionId, engine);
  if (!bot) { store.clear(key); return; }
  store.restore(key, bot);
}

/** Non-hook clear for the send path (e.g. a built-in pick whose catalog
 *  entry was disabled since). */
export function clearSelectedBot(root: string, sessionId: string | null, engine?: string): void {
  useSelectedBotStore.getState().clear(selectedBotKey(root, sessionId, engine));
}

/** Freeze the assembled prompt block onto this thread's pick. */
export function freezeSelectedBotBlock(
  root: string,
  sessionId: string | null,
  block: string,
  engine?: string,
): void {
  useSelectedBotStore
    .getState()
    .patch(selectedBotKey(root, sessionId, engine), { block, assembledAt: Date.now() });
}

/** Drop the frozen block so the next send re-assembles it (刷新上下文). */
export function refreshSelectedBotBlock(root: string, sessionId: string | null, engine?: string): void {
  useSelectedBotStore
    .getState()
    .patch(selectedBotKey(root, sessionId, engine), { block: undefined, assembledAt: undefined });
}

/** Move a draft-tab selection onto the freshly stamped native session id. */
export function migrateSelectedBot(root: string, sessionId: string, engine?: string): void {
  useSelectedBotStore.getState().migrate(selectedBotKey(root, null, engine), selectedBotKey(root, sessionId));
}

export function retargetSelectedBot(root: string, fromEngine: string, toEngine: string): void {
  useSelectedBotStore.getState().migrate(selectedBotKey(root, null, fromEngine), selectedBotKey(root, null, toEngine));
}

export function clearWorkspaceDraftBots(root: string): void {
  useSelectedBotStore.getState().clearWorkspaceDrafts(root);
}

/** Forget a deleted bot everywhere it was pinned. */
export function forgetBotSelection(botId: string): void {
  parkedBotStamps.delete(botId);
  useSelectedBotStore.getState().forgetBot(botId);
}

/** Drop the frozen block of every thread that has this bot pinned, so the
 *  next send in each of them re-assembles it (the editor's 刷新上下文).
 *  Returns how many threads were affected — 0 is worth reporting. */
export function refreshBotBlocks(botId: string): number {
  const identity = parkedBotStamps.get(botId);
  if (identity) identity.context = Symbol();
  const store = useSelectedBotStore.getState();
  let touched = 0;
  for (const [key, bot] of Object.entries(store.byThread)) {
    if (bot.id !== botId || bot.block === undefined) continue;
    store.patch(key, { block: undefined, assembledAt: undefined });
    touched += 1;
  }
  return touched;
}

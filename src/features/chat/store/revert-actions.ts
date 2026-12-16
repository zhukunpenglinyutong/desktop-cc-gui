import { ipc, type ForkPlan, type Message, type TurnAnchor, type TurnFilesPreview } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { sha256Hex } from "@/lib/sha256";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { engineSupportsFork, revertUnavailableReason } from "../fork";
import { inspectTurnFiles } from "../turn-snapshots";
import { getSelectedBot, restoreSelectedBot } from "@/features/bots/selected-bot";
import type { LoadHistoryPage, StoreGet, StoreSet } from "./context";
import { persistTabs, sameTab, sessionKey, type ActiveSession } from "./persistence";
import { buildRewindContext } from "./rewind-context";
import { sessionSelection } from "./selection";
import { EMPTY_SESSION, resolveLaunchModel, resolveSessionEffort, resolveSessionProvider, type SessionState } from "./stream";
import type { ChatStore, PendingRevert } from "./types";

const MAX_HISTORY_PAGES = 4;
const MAX_PREVIEW_ROWS = 500;

type ContextPlan =
  | { kind: "fresh" }
  | { kind: "native"; anchor: TurnAnchor }
  | { kind: "summary"; messages: Message[]; continuation: string };

type ReadyPreview = { context: ContextPlan; files: TurnFilesPreview };
export type RevertPreview = ReadyPreview | { error: string };

function canUseSummary(error: unknown) {
  const code = errorText(error);
  return code === "rewind_native_context_too_large" || code === "rewind_native_unavailable";
}

async function readPrefix(source: SessionState, anchor: TurnAnchor, load: (before: number | null) => ReturnType<LoadHistoryPage>) {
  let { messages, nextBefore } = source;
  let remaining = anchor.tailOccurrence;
  let prefix: Message[] | undefined;
  let previous: Message | undefined;
  let newer: Message[] = [];
  let pages = 0;
  if (!messages.length) ({ messages, nextBefore } = await load(null));
  for (;;) {
    if (prefix === undefined) {
      for (let i = messages.length - 1; i >= 0; i--) {
        const row = messages[i];
        const identified = anchor.liveTurnId ? row.liveTurnId === anchor.liveTurnId
          : anchor.transcriptTimestamp ? row.ts === anchor.transcriptTimestamp
          : remaining !== undefined || row.seq === anchor.seqHint;
        if (row.role !== "user" || !identified
          || sha256Hex(row.text) !== anchor.userTextSha256) continue;
        if (!anchor.liveTurnId && !anchor.transcriptTimestamp && remaining !== undefined && remaining > 0) {
          remaining--;
          continue;
        }
        prefix = messages.slice(0, i);
        newer = [...messages.slice(i), ...newer];
        break;
      }
      if (prefix === undefined) newer = [...messages, ...newer];
    } else {
      prefix = [...messages, ...prefix];
    }
    previous ??= prefix?.findLast((row) => row.role === "user");
    if (nextBefore === null || (previous && prefix && prefix.length >= MAX_PREVIEW_ROWS) || pages === MAX_HISTORY_PAGES) break;
    const page = await load(nextBefore);
    if (page.nextBefore !== null && page.nextBefore >= nextBefore) throw new Error("history pagination did not advance");
    ({ messages, nextBefore } = page);
    pages++;
  }
  if (!prefix || (!previous && nextBefore !== null)) {
    throw new Error("rewind target or preceding turn was not located");
  }
  return { prefix, previous, newer };
}

function unavailable(get: StoreGet, args: PendingRevert) {
  const { engine, sessionId, workspacePath } = args;
  const state = get();
  const key = sessionKey(engine, sessionId, workspacePath);
  return revertUnavailableReason({
    sessionId,
    remote: state.sessions.some((row) => row.engine === engine && row.sessionId === sessionId && row.remote),
    live: Boolean(state.streamingByKey[key] || state.bySession[key]?.streaming),
    pending: Boolean(state.forkingByKey[key]),
  });
}

export function createRevertActions({ set, get, loadHistoryPage }: { set: StoreSet; get: StoreGet; loadHistoryPage: LoadHistoryPage }): Pick<
  ChatStore, "revertTurn" | "requestRevert" | "dismissPendingRevert" | "confirmPendingRevert"
> {
  async function prepareContext(args: PendingRevert, requireSummary = false): Promise<ContextPlan> {
    const { engine, sessionId, workspacePath, turnAnchor, forkAnchor } = args;
    const native = !requireSummary && engineSupportsFork(engine);
    async function check(anchor: TurnAnchor): Promise<ContextPlan | undefined> {
      try {
        const verified = { ...anchor, rewindBefore: {
          userTextSha256: turnAnchor.userTextSha256,
          ...(turnAnchor.transcriptTimestamp ? { transcriptTimestamp: turnAnchor.transcriptTimestamp } : {}),
        } };
        const sourceRevision = await ipc.previewRewindFork(engine, sessionId, verified);
        return { kind: "native", anchor: { ...verified, sourceRevision } };
      } catch (error) {
        if (!canUseSummary(error)) throw error;
      }
    }
    if (native && forkAnchor) {
      const result = await check(forkAnchor);
      if (result) return result;
    }
    const source = get().bySession[sessionKey(engine, sessionId, workspacePath)] ?? EMPTY_SESSION;
    let history: Awaited<ReturnType<typeof readPrefix>>;
    try {
      history = await readPrefix(source, turnAnchor, (before) => loadHistoryPage(engine, sessionId, workspacePath, MAX_PREVIEW_ROWS, before));
    } catch {
      throw new Error(i18n.t("chat.revertHistoryFailed"));
    }
    const { prefix, previous, newer } = history;
    if (!previous) return { kind: "fresh" };
    if (native && !forkAnchor && previous.text.trim()) {
      const result = await check({
        userTextSha256: sha256Hex(previous.text),
        seqHint: previous.seq,
        tailOccurrence: newer.filter((row) => row.role === "user" && row.text === previous.text).length,
      });
      if (result) return result;
    }
    const messages = prefix.slice(-MAX_PREVIEW_ROWS);
    if (!messages.includes(previous)) messages.splice(0, 1, previous);
    return { kind: "summary", messages, continuation: buildRewindContext(prefix) };
  }

  async function prepare(args: PendingRevert, requireSummary = false): Promise<ReadyPreview> {
    const { engine, sessionId, workspacePath, turnAnchor } = args;
    const [context, files] = await Promise.all([
      prepareContext(args, requireSummary),
      inspectTurnFiles(engine, sessionId, workspacePath, turnAnchor),
    ]);
    return { context, files };
  }

  async function requestRevert(args: PendingRevert, requireSummary = false) {
    const pending = { ...args };
    set({ pendingRevert: pending, revertPreview: null });
    try {
      const preview = await prepare(pending, requireSummary);
      if (get().pendingRevert === pending) set({ revertPreview: preview });
    } catch (error) {
      if (get().pendingRevert === pending) set({ revertPreview: { error: errorText(error) } });
    }
  }

  async function apply(
    args: PendingRevert,
    input: ReadyPreview | (() => Promise<ReadyPreview>),
    showUpdatedPrompt = false,
  ) {
    if (unavailable(get, args)) return null;
    const { engine, sessionId, workspacePath, turnAnchor } = args;
    const key = sessionKey(engine, sessionId, workspacePath);
    const pendingKey = sessionKey(engine, null, workspacePath);
    const pendingBot = getSelectedBot(workspacePath, null, engine);
    const sourceBot = getSelectedBot(workspacePath, sessionId, engine);
    set((s) => ({ actionError: null, forkingByKey: { ...s.forkingByKey, [key]: true } }));
    let lockedPending = false;
    try {
      const { context, files } = typeof input === "function" ? await input() : input;
      const isPending = context.kind !== "native";
      const state = get();
      if (isPending) {
        if (state.streamingByKey[pendingKey] || state.forkingByKey[pendingKey]
          || state.bySession[pendingKey]?.rewindAttachments) {
          set({ actionError: i18n.t("chat.revertPendingBusy") });
          return null;
        }
        set({ forkingByKey: { ...state.forkingByKey, [pendingKey]: true } });
        lockedPending = true;
      }
      let plan: ForkPlan | undefined;
      if (context.kind === "native") {
        try {
          plan = await ipc.forkSession(engine, sessionId, context.anchor, true);
        } catch (error) {
          if (showUpdatedPrompt && canUseSummary(error)) {
            await requestRevert(args, true);
          } else {
            set({ actionError: i18n.t("chat.forkFailed", { reason: errorText(error) }) });
          }
          return null;
        }
      }
      let result = { reverted: [] as string[], conflicts: [] as string[] };
      if (files.files.length) {
        try {
          result = await ipc.restoreTurnFiles(engine, sessionId, workspacePath, turnAnchor, files.files);
          if (result.conflicts.length) {
            set({ actionError: i18n.t("chat.revertFileConflicts", { count: result.conflicts.length }) });
          }
        } catch (error) {
          set({ actionError: i18n.t("chat.revertFileRestoreFailed", { reason: errorText(error) }) });
        }
      }
      if (plan?.degraded?.length && !get().actionError) {
        set({ actionError: i18n.t("chat.forkDegraded", {
          items: plan.degraded.map((item) => i18n.t("chat.forkDegradedItem." + item)).join("、"),
        }) });
      }
      const replacement: ActiveSession = {
        engine: plan?.sourceEngine ?? engine,
        sessionId: plan?.targetSessionId ?? null,
        workspacePath: plan?.workspacePath ?? workspacePath,
      };
      const targetKey = sessionKey(replacement.engine, replacement.sessionId, replacement.workspacePath);
      set((s) => {
        const sourceTab: ActiveSession = s.openTabs.find((tab) => sameTab(tab, engine, sessionId, workspacePath))
          ?? { engine, sessionId, workspacePath };
        const source = s.bySession[key];
        const tabs = s.openTabs.filter((tab) => !sameTab(tab, replacement.engine, replacement.sessionId, replacement.workspacePath));
        const index = tabs.findIndex((tab) => sameTab(tab, engine, sessionId, workspacePath));
        const openTabs = index < 0
          ? [...tabs, replacement]
          : tabs.map((tab, i) => i === index ? replacement : tab);
        const bySession = { ...s.bySession };
        const drafts = { ...s.drafts };
        const composerAttachments = { ...s.composerAttachments };
        const parkedPendingChats = { ...s.parkedPendingChats };
        const displaced = s.openTabs.find((tab) => sameTab(tab, engine, null, workspacePath));
        if (isPending && (drafts[pendingKey] || composerAttachments[pendingKey] || pendingBot)) {
          parkedPendingChats[pendingKey] = {
            tab: displaced ?? { engine, sessionId: null, workspacePath },
            draft: drafts[pendingKey],
            attachments: composerAttachments[pendingKey],
            selectedBot: pendingBot,
          };
        }
        delete drafts[targetKey];
        delete composerAttachments[targetKey];
        if (context.kind === "native") {
          bySession[targetKey] = { ...(bySession[targetKey] ?? EMPTY_SESSION), rewindAttachments: true };
        } else {
          const activeProvider = resolveSessionProvider(sourceTab, source, s.providers[engine]);
          const requestedModel = resolveLaunchModel(sourceTab, source, s.models[engine]) || null;
          const before = context.kind === "summary" ? context.messages : [];
          bySession[targetKey] = {
            ...EMPTY_SESSION,
            activeProvider,
            activeModel: requestedModel,
            requestedModel,
            activeEffort: resolveSessionEffort(sourceTab, source),
            continuation: context.kind === "summary" ? context.continuation : undefined,
            rewindAttachments: true,
            messages: before.length ? [
              ...before, { seq: before.at(-1)!.seq + 1, role: "revert_notice", text: "", ts: null },
            ] : [],
          };
        }
        if (args.mode === "edit") {
          drafts[targetKey] = args.text;
          if (args.images.length) composerAttachments[targetKey] = { images: args.images, previews: {}, error: null };
        }
        persistTabs(openTabs, replacement);
        const handoff = s.pendingRuntimeSwitch;
        return {
          openTabs, active: replacement, activeEngine: replacement.engine, bySession, drafts,
          composerAttachments, parkedPendingChats,
          pendingRuntimeSwitch: isPending && handoff?.targetEngine === engine && handoff.workspacePath === workspacePath ? null : handoff,
        };
      });
      restoreSelectedBot(workspacePath, replacement.sessionId, sourceBot, replacement.engine);
      if (replacement.sessionId) {
        try {
          await get().selectSession(replacement.engine, replacement.sessionId, replacement.workspacePath);
        } catch {
          set({ actionError: i18n.t("chat.revertHistoryFailed") });
        }
      } else {
        emitSessionActivated(engine, null, sessionSelection(get(), engine, null, workspacePath));
      }
      return { result, key: targetKey };
    } finally {
      set((s) => {
        const forkingByKey = { ...s.forkingByKey };
        delete forkingByKey[key];
        if (lockedPending) delete forkingByKey[pendingKey];
        return { forkingByKey };
      });
    }
  }

  return {
    revertTurn: async (engine, sessionId, workspacePath, turnAnchor, forkAnchor) => {
      const args: PendingRevert = { engine, sessionId, workspacePath, turnAnchor, forkAnchor, mode: "revert", text: "", images: [] };
      try {
        return (await apply(args, () => prepare(args)))?.result ?? null;
      } catch (error) {
        set({ actionError: i18n.t("chat.forkFailed", { reason: errorText(error) }) });
        return null;
      }
    },
    requestRevert,
    dismissPendingRevert: () => set({ pendingRevert: null, revertPreview: null }),
    confirmPendingRevert: async () => {
      const { pendingRevert, revertPreview } = get();
      if (!pendingRevert || !revertPreview || "error" in revertPreview) return;
      set({ pendingRevert: null, revertPreview: null });
      const result = await apply(pendingRevert, revertPreview, true);
      return pendingRevert.mode === "edit" ? result?.key : undefined;
    },
  };
}

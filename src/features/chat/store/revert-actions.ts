import { ipc, type ForkPlan, type Message, type TurnAnchor, type TurnFilesPreview } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { sha256Hex } from "@/lib/sha256";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { engineSupportsFork, revertUnavailableReason } from "../fork";
import { inspectTurnFiles } from "../turn-snapshots";
import { getSelectedBot, restoreSelectedBot } from "@/features/bots/selected-bot";
import { dropComposerState } from "./attachments";
import type { LoadHistoryPage, StoreGet, StoreSet } from "./context";
import { watchTab } from "./ownership";
import { persistTabs, sameTab, sessionKey, type ActiveSession } from "./persistence";
import { buildRewindContext } from "./rewind-context";
import { sessionSelection } from "./selection";
import { EMPTY_SESSION, resolveLaunchModel, resolveSessionEffort, resolveSessionProvider, type SessionState } from "./stream";
import type { ChatStore, PendingRevert } from "./types";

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

const AMBIGUOUS_TARGET_ERROR =
  "rewind_source_changed: selected turn is ambiguous; refresh the conversation and try again";

type PageLoader = (before: number | null) => ReturnType<LoadHistoryPage>;

async function* historyPages(source: SessionState | null, load: PageLoader) {
  let before: number | null = null;
  let page = source?.messages.length ? source : await load(null);
  for (;;) {
    const { messages, nextBefore } = page;
    if ((!messages.length && (before !== null || nextBefore !== null)) ||
      (nextBefore !== null && (!Number.isSafeInteger(nextBefore) || nextBefore <= 0 ||
        (before !== null && nextBefore >= before)))) {
      throw new Error("history pagination did not advance");
    }
    yield messages;
    if (nextBefore === null) return;
    before = nextBefore;
    page = await load(before);
  }
}

function predecessorAnchor(previous: Message, newerUsers: Message[]): TurnAnchor {
  return {
    userTextSha256: sha256Hex(previous.text),
    seqHint: previous.seq,
    tailOccurrence: newerUsers.filter((row) => row.text === previous.text).length,
  };
}

// The live ID must identify one transcript row and that row's timestamp must
// in turn identify one native target. Neither old positional hint proves this.
async function recoverLiveBoundary(load: PageLoader, anchor: TurnAnchor, selected: TurnAnchor): Promise<TurnAnchor> {
  const users: Message[] = [];
  for await (const rows of historyPages(null, load)) {
    for (let i = rows.length - 1; i >= 0; i--) {
      if (rows[i].role === "user") users.push(rows[i]);
    }
  }
  const matches = users.filter((row) => row.liveTurnId === selected.liveTurnId);
  const target = matches[0];
  if (matches.length !== 1 || !target.ts || sha256Hex(target.text) !== selected.userTextSha256 ||
    users.some((row) => row !== target && row.text === target.text && row.ts === target.ts)) {
    throw new Error(AMBIGUOUS_TARGET_ERROR);
  }
  const index = users.indexOf(target);
  const previous = users[index + 1];
  if (!previous || sha256Hex(previous.text) !== anchor.userTextSha256) {
    throw new Error(AMBIGUOUS_TARGET_ERROR);
  }
  const newer = users.slice(0, index + 1);
  return {
    ...predecessorAnchor(previous, newer),
    rewindBefore: {
      userTextSha256: selected.userTextSha256,
      transcriptTimestamp: target.ts,
      transcriptSeq: target.seq,
      tailOccurrence: newer.filter((row) => row.text === target.text).length - 1,
    },
  };
}

async function readPrefix(source: SessionState, anchor: TurnAnchor, load: PageLoader) {
  let laterMatches = 0;
  const targetIndex = (rows: readonly Message[]) => {
    const candidates = rows.flatMap((row, index) =>
      row.role === "user" && sha256Hex(row.text) === anchor.userTextSha256 ? [{ row, index }] : [],
    );
    if (!candidates.length) return;
    const tailIndex = candidates.length - 1 - ((anchor.tailOccurrence ?? 0) - laterMatches);
    laterMatches += candidates.length;
    if (anchor.liveTurnId) {
      const live = candidates.filter(({ row }) => row.liveTurnId === anchor.liveTurnId);
      if (live.length > 1) throw new Error(AMBIGUOUS_TARGET_ERROR);
      if (live.length === 1) return live[0].index;
      if (!anchor.transcriptTimestamp) return;
    }
    const timestamped = anchor.transcriptTimestamp
      ? candidates.filter(({ row }) => row.ts === anchor.transcriptTimestamp)
      : [];
    // Page-local uniqueness is not transcript uniqueness. A newer duplicate
    // can be the only match in this page while the selected row is older.
    if (timestamped.length === 1 && (anchor.seqHint === undefined || timestamped[0].row.seq === anchor.seqHint)) {
      return timestamped[0].index;
    }
    if (anchor.transcriptTimestamp && !timestamped.length) return;
    // `tailOccurrence` counts every same-text user turn from the end of the
    // conversation. It is only valid against the full candidate list; indexing
    // the timestamp-filtered subset with it selects an older message whenever
    // same-text turns exist outside the filter.
    if (anchor.tailOccurrence !== undefined) {
      const tail = candidates[tailIndex];
      if (tail && (timestamped.length === 0 || tail.row.ts === anchor.transcriptTimestamp)) {
        // An identical append can shift the tail onto a different row even
        // when the two rows share a timestamp. Never use a drifted offset.
        if ((anchor.seqHint !== undefined || candidates.length > 1) && tail.row.seq !== anchor.seqHint) {
          throw new Error(AMBIGUOUS_TARGET_ERROR);
        }
        return tail.index;
      }
      return;
    }
    if (anchor.seqHint !== undefined) {
      const scoped = timestamped.length > 1 ? timestamped : candidates;
      const exact = scoped.filter(({ row }) => row.seq === anchor.seqHint);
      if (exact.length === 1) return exact[0].index;
      if (!exact.length) return;
    }
    throw new Error(AMBIGUOUS_TARGET_ERROR);
  };

  // Pages arrive newest first. Only materialize the prefix once, even when
  // thousands of tool rows separate the selected turn and its predecessor.
  const prefixPages: Message[][] = [];
  const newerUsers: Message[] = [];
  for await (const messages of historyPages(source, load)) {
    let earlier = messages;
    if (!prefixPages.length) {
      const index = targetIndex(messages);
      for (let i = index ?? 0; i < messages.length; i++) {
        if (messages[i].role === "user") newerUsers.push(messages[i]);
      }
      if (index === undefined) continue;
      earlier = messages.slice(0, index);
    }
    prefixPages.push(earlier);
    const previous = earlier.findLast((row) => row.role === "user");
    if (previous) return { prefix: prefixPages.reverse().flat(), previous, newerUsers };
  }
  if (prefixPages.length) return null; // Confirmed beginning of history.
  throw new Error(laterMatches ? AMBIGUOUS_TARGET_ERROR : i18n.t("chat.revertHistoryFailed"));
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

function pendingInUse(state: ChatStore, key: string) {
  const pending = state.bySession[key];
  return Boolean(state.streamingByKey[key] || pending?.streaming || pending?.loading ||
    pending?.queue.length || pending?.rewindAttachments || pending?.continuation);
}

export function createRevertActions({ set, get, loadHistoryPage }: { set: StoreSet; get: StoreGet; loadHistoryPage: LoadHistoryPage }): Pick<
  ChatStore, "revertTurn" | "requestRevert" | "dismissPendingRevert" | "confirmPendingRevert"
> {
  async function prepareContext(args: PendingRevert, requireSummary: boolean, isCurrent: () => boolean): Promise<ContextPlan> {
    const { engine, sessionId, workspacePath, turnAnchor, forkAnchor } = args;
    const native = !requireSummary && engineSupportsFork(engine);
    function checkCurrent() {
      if (!isCurrent()) throw new DOMException("Rewind preview cancelled", "AbortError");
    }
    async function load(before: number | null, forceReload = false) {
      checkCurrent();
      try {
        return await loadHistoryPage(engine, sessionId, workspacePath, MAX_PREVIEW_ROWS, before, undefined, forceReload);
      } catch (cause) {
        throw new Error(i18n.t("chat.revertHistoryFailed"), { cause });
      }
    }
    async function preview(verified: TurnAnchor): Promise<ContextPlan | undefined> {
      checkCurrent();
      try {
        const sourceRevision = await ipc.previewRewindFork(engine, sessionId, verified);
        return { kind: "native", anchor: { ...verified, sourceRevision } };
      } catch (error) {
        if (!canUseSummary(error)) throw error;
      }
    }
    async function check(anchor: TurnAnchor) {
      try {
        return await preview({ ...anchor, rewindBefore: {
          userTextSha256: turnAnchor.userTextSha256,
          ...(turnAnchor.tailOccurrence !== undefined ? { tailOccurrence: turnAnchor.tailOccurrence } : {}),
          ...(turnAnchor.transcriptTimestamp ? {
            transcriptTimestamp: turnAnchor.transcriptTimestamp,
            transcriptSeq: turnAnchor.seqHint,
          } : {}),
        } });
      } catch (error) {
        if (!turnAnchor.liveTurnId || turnAnchor.transcriptTimestamp || anchor.sourceRevision ||
          !errorText(error).startsWith("rewind_source_changed: selected message is ambiguous")) throw error;
        const verified = await recoverLiveBoundary((before) => load(before, before === null), anchor, turnAnchor);
        return preview(verified);
      }
    }
    if (native && forkAnchor) {
      const result = await check(forkAnchor);
      if (result) return result;
    }
    const source = get().bySession[sessionKey(engine, sessionId, workspacePath)] ?? EMPTY_SESSION;
    const history = await readPrefix(source, turnAnchor, load);
    if (!history) return { kind: "fresh" };
    const { prefix, previous, newerUsers } = history;
    if (native && !forkAnchor && previous.text.trim()) {
      const result = await check(predecessorAnchor(previous, newerUsers));
      if (result) return result;
    }
    const messages = prefix.slice(-MAX_PREVIEW_ROWS);
    if (!messages.includes(previous)) messages.splice(0, 1, previous);
    return { kind: "summary", messages, continuation: buildRewindContext(prefix) };
  }

  async function prepare(args: PendingRevert, isCurrent: () => boolean, requireSummary = false): Promise<ReadyPreview> {
    const { engine, sessionId, workspacePath, turnAnchor } = args;
    const [context, files] = await Promise.all([
      prepareContext(args, requireSummary, isCurrent),
      inspectTurnFiles(engine, sessionId, workspacePath, turnAnchor),
    ]);
    return { context, files };
  }

  async function requestRevert(args: PendingRevert, requireSummary = false) {
    const pending = { ...args };
    set({ pendingRevert: pending, revertPreview: null });
    try {
      const preview = await prepare(pending, () => get().pendingRevert === pending, requireSummary);
      if (get().pendingRevert === pending) set({ revertPreview: preview });
    } catch (error) {
      if (get().pendingRevert === pending) set({ revertPreview: { error: errorText(error) } });
    }
  }

  async function apply(
    args: PendingRevert,
    input?: ReadyPreview,
    showUpdatedPrompt = false,
  ) {
    if (unavailable(get, args)) return null;
    const { engine, sessionId, workspacePath, turnAnchor } = args;
    const key = sessionKey(engine, sessionId, workspacePath);
    const pendingKey = sessionKey(engine, null, workspacePath);
    const sourceTabWasOpen = get().openTabs.some((tab) => sameTab(tab, engine, sessionId, workspacePath));
    const tab = watchTab(key);
    const isCurrent = () => tab.isCurrent() && (!sourceTabWasOpen ||
      get().openTabs.some((item) => sameTab(item, engine, sessionId, workspacePath)));
    let lockedPending = false;
    try {
      set((s) => ({ actionError: null, forkingByKey: { ...s.forkingByKey, [key]: true } }));
      const { context, files } = input ?? await prepare(args, isCurrent);
      if (!isCurrent()) return null;
      const isPending = context.kind !== "native";
      const state = get();
      if (isPending) {
        if (state.forkingByKey[pendingKey] || pendingInUse(state, pendingKey)) {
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
          if (!isCurrent()) return null;
          if (showUpdatedPrompt && canUseSummary(error)) {
            await requestRevert(args, true);
          } else {
            set({ actionError: i18n.t("chat.forkFailed", { reason: errorText(error) }) });
          }
          return null;
        }
      }
      // A closed and reopened tab has the same session key but a new owner.
      // Check before starting a restore, and again when its IPC completes.
      if (!isCurrent()) return null;
      let result = { reverted: [] as string[], conflicts: [] as string[] };
      if (files.files.length) {
        try {
          result = await ipc.restoreTurnFiles(engine, sessionId, workspacePath, turnAnchor, files.files);
          if (!isCurrent()) return null;
          if (result.conflicts.length) {
            set({ actionError: i18n.t("chat.revertFileConflicts", { count: result.conflicts.length }) });
          }
        } catch (error) {
          if (!isCurrent()) return null;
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
      if (!isCurrent()) return null;
      if (isPending && pendingInUse(get(), pendingKey)) {
        const restored = result.reverted.length
          ? i18n.t("chat.revertAlreadyRestored", { count: result.reverted.length }) : null;
        set({ actionError: [get().actionError, restored, i18n.t("chat.revertPendingBusy")].filter(Boolean).join(" ") });
        return null;
      }
      // Capture the assistants alongside the drafts, after all IPC awaits.
      const pendingBot = getSelectedBot(workspacePath, null, engine);
      const sourceBot = getSelectedBot(workspacePath, sessionId, engine);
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
        let composerAttachments = { ...s.composerAttachments };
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
        // This edit/revert reuses (or replaces) the target composer slot.
        // Retire pastes still being saved for the displaced draft so a late
        // IPC result cannot land in the new edit page; already landed
        // attachments stay in the parked draft above.
        const retired = dropComposerState(
          { composerAttachments, composerAttachmentMoves: s.composerAttachmentMoves },
          [targetKey],
        );
        composerAttachments = retired.composerAttachments;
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
          composerAttachments, composerAttachmentMoves: retired.composerAttachmentMoves, parkedPendingChats,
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
      tab.release();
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
        return (await apply(args))?.result ?? null;
      } catch (error) {
        if (error instanceof DOMException && error.name === "AbortError") return null;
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

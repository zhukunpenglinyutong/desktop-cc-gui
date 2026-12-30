import { ipc, type ForkPlan, type Message, type TurnAnchor, type TurnFilesPreview } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { sha256Hex } from "@/lib/sha256";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { engineSupportsFork, revertUnavailableReason } from "../fork";
import { inspectTurnFiles } from "../turn-snapshots";
import { getSelectedBot, parkSelectedBot, restoreSelectedBot, watchSelectedBot } from "@/features/bots/selected-bot";
import { getConversationModeState } from "@/features/plugins/conversation/state";
import { dropComposerState } from "./attachments";
import type { LoadHistoryPage, StoreGet, StoreSet, StoreSubscribe } from "./context";
import { watchDraft, watchTab, type OwnershipLease } from "./ownership";
import { sameTab, sessionKey, type ActiveSession } from "./persistence";
import { buildRewindContext } from "./rewind-context";
import { sessionSelection } from "./selection";
import { sameSessionTarget } from "./session-deletion";
import { composerSourceChanged, historyRoute } from "./session-utils";
import { EMPTY_SESSION, resolveLaunchModel, resolveSessionEffort, resolveSessionProvider, type SessionState } from "./stream";
import type { TabHelpers } from "./tabs";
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
    // Both live-id recovery and prefix lookup must stop at the same boundary
    // as the timeline. Earlier pages belong to the read-only summary.
    const notice = messages.findLastIndex((row) => row.role === "revert_notice");
    if (notice >= 0) {
      yield messages.slice(notice + 1);
      return;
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

function watchSource(get: StoreGet, args: PendingRevert, allowClosed: boolean): OwnershipLease {
  const { engine, sessionId, workspacePath } = args;
  const key = sessionKey(engine, sessionId, workspacePath);
  const tab = watchTab(key);
  const initial = get();
  const wasOpen = initial.openTabs.some((item) => sameTab(item, engine, sessionId, workspacePath));
  const messages = initial.bySession[key]?.messages;
  const meta = historyRoute(initial, engine, sessionId, workspacePath);
  return {
    release: tab.release,
    isCurrent() {
      const s = get();
      if (!tab.isCurrent() || s.archivedSessionKeys[key] || s.streamingByKey[key] || s.bySession[key]?.streaming ||
          s.bySession[key]?.messages !== messages || composerSourceChanged(s, args) ||
          getConversationModeState().isTabCloseBlocked(key, workspacePath)) return false;
      const row = historyRoute(s, engine, sessionId, workspacePath);
      if (row?.remote || (meta && (!row || !sameSessionTarget(row, meta) ||
          row.fileMtimeMs !== meta.fileMtimeMs || row.fileSize !== meta.fileSize))) return false;
      const open = s.openTabs.some((item) => sameTab(item, engine, sessionId, workspacePath));
      return wasOpen ? open : allowClosed && !open;
    },
  };
}

function launchSelection(s: ChatStore, tab: ActiveSession, key: string) {
  const session = s.bySession[key];
  return {
    model: resolveLaunchModel(tab, session, s.models[tab.engine]) || null,
    effort: resolveSessionEffort(tab, session, s.efforts[tab.engine]) ?? null,
    provider: resolveSessionProvider(tab, session, s.providers[tab.engine]) ?? null,
  };
}

function nativeTargetOccupied(s: ChatStore, target: ActiveSession, key: string) {
  const { engine, sessionId, workspacePath } = target;
  return Boolean(s.archivedSessionKeys[key] || s.forkingByKey[key] || s.streamingByKey[key] || s.retryingByKey[key] ||
    s.bySession[key] || s.drafts[key] !== undefined || s.composerAttachments[key] ||
    s.openTabs.some((tab) => tab.engine === engine && tab.sessionId === sessionId) ||
    composerSourceChanged(s, target) || getSelectedBot(workspacePath, sessionId, engine));
}

interface RevertDeps {
  set: StoreSet;
  get: StoreGet;
  subscribe: StoreSubscribe;
  eventTeardowns: Array<() => void>;
  loadHistoryPage: LoadHistoryPage;
  replaceTab: TabHelpers["replaceTab"];
}

export function createRevertActions({ set, get, subscribe, eventTeardowns, loadHistoryPage, replaceTab }: RevertDeps): Pick<
  ChatStore, "revertTurn" | "requestRevert" | "dismissPendingRevert" | "confirmPendingRevert"
> {
  async function prepareContext(
    args: PendingRevert, requireSummary: boolean, isCurrent: () => boolean,
    inspection: Promise<TurnFilesPreview>,
  ): Promise<ContextPlan> {
    const { engine, sessionId, workspacePath, turnAnchor, forkAnchor } = args;
    const native = !requireSummary && engineSupportsFork(engine);
    function checkCurrent() {
      if (!isCurrent()) throw new DOMException("Rewind preview cancelled", "AbortError");
    }
    async function load(before: number | null, forceReload = false) {
      checkCurrent();
      try {
        const page = await loadHistoryPage(engine, sessionId, workspacePath, MAX_PREVIEW_ROWS, before, undefined, forceReload);
        checkCurrent();
        return page;
      } catch (cause) {
        checkCurrent();
        throw new Error(i18n.t("chat.revertHistoryFailed"), { cause });
      }
    }
    async function preview(verified: TurnAnchor): Promise<ContextPlan | undefined> {
      checkCurrent();
      try {
        const sourceRevision = await ipc.previewRewindFork(engine, sessionId, verified);
        checkCurrent();
        return { kind: "native", anchor: { ...verified, sourceRevision } };
      } catch (error) {
        checkCurrent();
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
        // Native history usually lacks renderer run ids. A verified snapshot
        // can supply the unique timestamp. The host still checks adjacency,
        // timestamp uniqueness and the source revision before copying.
        const files = await inspection;
        checkCurrent();
        if (files.available && files.transcriptTimestamp) {
          return preview({ ...anchor, rewindBefore: {
            userTextSha256: turnAnchor.userTextSha256,
            transcriptTimestamp: files.transcriptTimestamp,
            tailOccurrence: turnAnchor.tailOccurrence,
          } });
        }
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
    checkCurrent();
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
    const inspection = inspectTurnFiles(engine, sessionId, workspacePath, turnAnchor);
    const [context, files] = await Promise.all([prepareContext(args, requireSummary, isCurrent, inspection), inspection]);
    return { context, files };
  }

  // The dialog owns the exact lease and preflight result until confirmation
  // transfers both to apply. External close/archive can also dismiss it.
  let dialog: { pending: PendingRevert; owner: OwnershipLease; ready?: ReadyPreview; priorError: string | null } | undefined;
  const leases = new Set<OwnershipLease>();
  function hold(lease: OwnershipLease) {
    leases.add(lease);
    return lease;
  }
  function release(lease: OwnershipLease) {
    lease.release();
    leases.delete(lease);
  }
  function releaseDialog() {
    if (dialog) release(dialog.owner);
    dialog = undefined;
  }
  function dismissPendingRevert() {
    releaseDialog();
    set({ pendingRevert: null, revertPreview: null });
  }
  eventTeardowns.push(subscribe(() => {
    if (!dialog) return;
    const { pendingRevert, revertPreview } = get();
    if (pendingRevert !== dialog.pending) releaseDialog();
    else if (!dialog.owner.isCurrent() || (dialog.ready && revertPreview !== dialog.ready)) dismissPendingRevert();
  }), () => {
    dialog = undefined;
    for (const lease of leases) release(lease);
  });

  async function requestRevert(args: PendingRevert, requireSummary = false) {
    releaseDialog();
    const pending = {
      ...args, images: [...args.images], turnAnchor: { ...args.turnAnchor },
      forkAnchor: args.forkAnchor && { ...args.forkAnchor },
    };
    const owner = hold(watchSource(get, pending, false));
    // A rendered timeline can outlive its tab. Acknowledge the click with
    // a disabled dialog, without preflighting or authorizing a missing owner.
    if (!owner.isCurrent()) {
      release(owner);
      set({ pendingRevert: pending, revertPreview: { error: i18n.t("chat.revertHistoryFailed") } });
      return;
    }
    dialog = { pending, owner, priorError: get().actionError };
    set({ pendingRevert: pending, revertPreview: null });
    const current = () => dialog?.pending === pending && owner.isCurrent();
    if (!current()) return;
    try {
      const preview = await prepare(pending, current, requireSummary);
      if (dialog?.pending === pending && owner.isCurrent()) {
        dialog.ready = preview;
        set({ revertPreview: preview });
      }
    } catch (error) {
      if (!current()) return;
      releaseDialog();
      set({ revertPreview: { error: errorText(error) } });
    }
  }

  function report(...messages: (string | undefined)[]) {
    const text = messages.filter(Boolean).join(" ");
    if (text) set((s) => ({ actionError: [s.actionError, text].filter(Boolean).join(" ") }));
  }

  async function apply(args: PendingRevert, owner: OwnershipLease, input?: ReadyPreview, priorError = get().actionError) {
    const { engine, sessionId, workspacePath, turnAnchor } = args;
    const key = sessionKey(engine, sessionId, workspacePath);
    const pendingKey = sessionKey(engine, null, workspacePath);
    const isCurrent = owner.isCurrent;
    if (!isCurrent() || unavailable(get, args)) {
      release(owner);
      return null;
    }
    const state = get();
    const source = state.openTabs.find((tab) => sameTab(tab, engine, sessionId, workspacePath))
      ?? { engine, sessionId, workspacePath };
    const launch = launchSelection(state, source, key);
    const targetLeases: OwnershipLease[] = [];
    function watchTarget(lease: OwnershipLease) {
      targetLeases.push(hold(lease));
      return lease;
    }
    let lockedPending = false;
    try {
      set((s) => ({
        actionError: s.actionError === priorError ? null : s.actionError,
        forkingByKey: { ...s.forkingByKey, [key]: true },
      }));
      if (!isCurrent()) return null;
      const { context, files } = input ?? await prepare(args, isCurrent);
      if (!isCurrent()) return null;
      let plan: ForkPlan | undefined;
      if (context.kind === "native") {
        try {
          plan = await ipc.forkSession(engine, sessionId, context.anchor, true);
        } catch (error) {
          if (!isCurrent()) return null;
          if (input && canUseSummary(error)) await requestRevert(args, true);
          else report(i18n.t("chat.forkFailed", { reason: errorText(error) }));
          return null;
        }
      } else {
        if (get().forkingByKey[pendingKey] || pendingInUse(get(), pendingKey)) {
          report(i18n.t("chat.revertPendingBusy"));
          return null;
        }
        lockedPending = true;
        set((s) => ({ forkingByKey: { ...s.forkingByKey, [pendingKey]: true } }));
      }
      if (!isCurrent()) return null;
      const replacement: ActiveSession = {
        engine: plan?.sourceEngine ?? engine,
        sessionId: plan?.targetSessionId ?? null,
        workspacePath: plan?.workspacePath ?? workspacePath,
        ...(launch.model && { model: launch.model }),
      };
      const targetKey = sessionKey(replacement.engine, replacement.sessionId, replacement.workspacePath);
      // The fork is already persisted. A sessions_changed scan can expose it
      // to another composer before the file restore returns.
      const watchBot = () => watchTarget(watchSelectedBot(replacement.workspacePath, replacement.sessionId, replacement.engine));
      const nativeBot = plan && watchBot();
      if (plan) {
        watchTarget(watchTab(targetKey));
        watchTarget(watchDraft(targetKey));
      }
      const targetChanged = (s: ChatStore) => plan
        ? targetLeases.some((lease) => !lease.isCurrent()) || nativeTargetOccupied(s, replacement, targetKey)
        : pendingInUse(s, pendingKey);
      const changedMessage = () => i18n.t(plan ? "chat.revertTargetChanged" : "chat.revertPendingBusy");
      if (targetChanged(get())) {
        report(changedMessage());
        return null;
      }
      let result: Awaited<ReturnType<typeof ipc.restoreTurnFiles>> = { reverted: [], conflicts: [] };
      let failure: string | undefined;
      if (files.files.length) {
        try {
          result = await ipc.restoreTurnFiles(engine, sessionId, workspacePath, turnAnchor, files.files);
        } catch (error) {
          failure = errorText(error);
        }
      }
      const conflicts = result.conflicts.length
        ? i18n.t("chat.revertFileConflicts", { count: result.conflicts.length }) : undefined;
      const restored = result.reverted.length
        ? i18n.t("chat.revertAlreadyRestored", { count: result.reverted.length }) : undefined;
      if (!isCurrent()) {
        if (restored) report(restored, conflicts);
        return null;
      }
      const sourceBot = parkSelectedBot(getSelectedBot(workspacePath, sessionId, engine));
      const botLease = nativeBot ?? watchBot();
      const committed = replaceTab(source, replacement, (s) => {
        // Validate inside the same transaction that retires uploads, clears
        // the previous edit and installs this draft. No speculative cleanup.
        if (!isCurrent() || targetChanged(s)) return null;
        const parkedPendingChats = { ...s.parkedPendingChats };
        if (!plan) {
          const pendingBot = getSelectedBot(workspacePath, null, engine);
          if (s.drafts[pendingKey] || s.composerAttachments[pendingKey] || pendingBot) {
            parkedPendingChats[pendingKey] = {
              tab: s.openTabs.find((tab) => sameTab(tab, engine, null, workspacePath))
                ?? { engine, sessionId: null, workspacePath },
              draft: s.drafts[pendingKey],
              attachments: s.composerAttachments[pendingKey],
              selectedBot: parkSelectedBot(pendingBot),
            };
          }
        }
        const drafts = { ...s.drafts };
        delete drafts[targetKey];
        const retired = dropComposerState(s, [targetKey]);
        const composerAttachments = { ...retired.composerAttachments };
        if (args.mode === "edit") {
          drafts[targetKey] = args.text;
          if (args.images.length) composerAttachments[targetKey] = { images: args.images, previews: {}, error: null };
        }
        const before = context.kind === "summary" ? context.messages : [];
        const next: SessionState = {
          ...EMPTY_SESSION,
          activeProvider: launch.provider,
          activeModel: launch.model,
          requestedModel: launch.model,
          activeEffort: launch.effort,
          rewindAttachments: true,
          continuation: context.kind === "summary" ? context.continuation : undefined,
          messages: before.length ? [
            ...before, { seq: before.at(-1)!.seq + 1, role: "revert_notice", text: "", ts: null },
          ] : [],
        };
        const handoff = s.pendingRuntimeSwitch;
        return {
          bySession: { ...s.bySession, [targetKey]: next }, drafts, parkedPendingChats,
          composerAttachments, composerAttachmentMoves: retired.composerAttachmentMoves,
          pendingRuntimeSwitch: !plan && handoff?.targetEngine === engine && handoff.workspacePath === workspacePath ? null : handoff,
        };
      });
      if (!committed) {
        report(restored, conflicts, failure, changedMessage());
        return null;
      }
      if (botLease.isCurrent() && get().openTabs.includes(replacement)) {
        restoreSelectedBot(replacement.workspacePath, replacement.sessionId, sourceBot.read(), replacement.engine);
      }
      report(conflicts, failure && i18n.t("chat.revertFileRestoreFailed", { reason: failure }),
        plan?.degraded?.length ? i18n.t("chat.forkDegraded", {
          items: plan.degraded.map((item) => i18n.t("chat.forkDegradedItem." + item)).join("、"),
        }) : undefined);
      if (get().active === replacement) {
        if (replacement.sessionId) {
          // The original leases ended at the committed replacement. A late
          // history response must not focus a subsequently reopened tab.
          const installed = watchTarget(watchTab(targetKey));
          try {
            await get().selectSession(replacement.engine, replacement.sessionId, replacement.workspacePath);
          } catch {
            if (installed.isCurrent()) report(i18n.t("chat.revertHistoryFailed"));
          }
          if (!installed.isCurrent()) return { result, key: undefined };
        } else {
          emitSessionActivated(engine, null, sessionSelection(get(), engine, null, workspacePath));
        }
      }
      return { result, key: targetKey };
    } finally {
      release(owner);
      for (const lease of targetLeases) release(lease);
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
        return (await apply(args, hold(watchSource(get, args, true))))?.result ?? null;
      } catch (error) {
        if (error instanceof DOMException && error.name === "AbortError") return null;
        report(i18n.t("chat.forkFailed", { reason: errorText(error) }));
        return null;
      }
    },
    requestRevert,
    dismissPendingRevert,
    confirmPendingRevert: async () => {
      const { pendingRevert, revertPreview } = get();
      if (!dialog || !dialog.ready || dialog.pending !== pendingRevert || dialog.ready !== revertPreview) return;
      const { owner, ready, priorError } = dialog;
      dialog = undefined;
      set({ pendingRevert: null, revertPreview: null });
      const result = await apply(pendingRevert, owner, ready, priorError);
      return pendingRevert.mode === "edit" ? result?.key : undefined;
    },
  };
}

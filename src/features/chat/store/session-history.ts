import { historyOccupancy, parseUsage } from "../usage";
import { isVisibleAssistantReply } from "../visible-reply";
import { modelDisplayName } from "../model-display-name";
import { dropComposerState } from "./attachments";
import { historyRoute, matchesHistorySource, sourceConflict } from "./session-utils";
import { joinCodexPatches } from "../codex-patches";
import { ipc, type Message } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { writeStored } from "@/lib/storage";
import { ENGINE_PREF_KEY, persistActiveTab, persistTabs, sameTab, sessionKey, type ActiveSession } from "./persistence";
import {
  applyHistoryReceipts,
  applyPendingStream,
  drainPending,
  EMPTY_SESSION,
  patchSession,
  rememberReplyOverlap,
  sameToolValue,
  beginRefreshCheck,
  cancelRefreshCheck,
  hasUnackedSend,
  routedRunsFor,
  runRouting,
  stoppingRuns,
} from "./stream";
import { mergePlanReviewHistory, planReviewsIn, updatePendingPlanReviews } from "./plan-review";
import i18n from "@/lib/i18n";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { sessionSelection } from "./selection";
import { dispatchSessionRestored } from "@/features/plugins/runtime/hooks";
import { sessionLifecycleBase } from "./lifecycle";
import type { ChatStore } from "./types";
import { isCompactSummaryRow } from "../internal-rows";
import type { SessionState } from "./stream";
import type { PlanReview, SessionMeta } from "@/lib/ipc";
import type { SessionDeps } from "./sessions";
import { markTranscriptRows } from "./subagent-status-rows";
import { windowsAgyWorkspace } from "./session-catalog";
import type { SubagentStatusRefresh } from "./subagent-status-refresh";

export function omitKey(rec: Record<string, boolean>, key: string) {
  const next = { ...rec };
  delete next[key];
  return next;
}

function pendingControl(row: Message): boolean {
  return row.question?.status === "pending" || (row.grant?.status === "pending" && !!row.path);
}

/** Keep the original callback identity even when history occupies its seq. */
function appendAfterHistory(history: Message[], rows: Message[]): Message[] {
  if (!rows.length) return history;
  let seq = history.at(-1)?.seq ?? 0;
  return [...history, ...rows.map((row) => {
    seq = Math.max(seq + 1, row.seq);
    if (seq === row.seq) return row;
    return pendingControl(row)
      ? { ...row, seq, actionSeq: row.actionSeq ?? row.seq }
      : { ...row, seq };
  })];
}

function matchesTranscriptRow(saved: Message, incoming: Message): boolean {
  if (saved.role !== incoming.role) return false;
  if (saved.role === "tool" && saved.toolCallId && incoming.toolCallId) {
    return saved.toolCallId === incoming.toolCallId;
  }
  if (saved.text !== incoming.text) return false;
  if (saved.role === "tool") {
    return (saved.path ?? null) === (incoming.path ?? null) && sameToolValue(saved.args, incoming.args)
      && (saved.result === undefined || incoming.result === undefined || sameToolValue(saved.result, incoming.result));
  }
  return saved.role === "assistant" || saved.role === "thinking" ||
    (saved.role === "user" && sameToolValue(saved.images, incoming.images));
}

/** Native transcripts lack host generation spans. During a same-session
 * reload keep a measured pair only for an unchanged prompt and reply at the
 * same positions with matching billing. Never infer a speed from wall time. */
function retainMeasuredSpans(history: Message[], prior: Message[]): Message[] {
  if (!prior.some(row => row.generationMs != null)) return history;
  // A duplicated ordinal on either side cannot identify a unique pair.
  const bySeq = new Map<number, Message>();
  const ambiguous = new Set<number>();
  for (const row of prior) {
    if (bySeq.has(row.seq)) ambiguous.add(row.seq);
    bySeq.set(row.seq, row);
  }
  const seen = new Set<number>();
  for (const row of history) {
    if (seen.has(row.seq)) ambiguous.add(row.seq);
    seen.add(row.seq);
  }
  let samePrompt = false;
  return history.map(row => {
    const old = ambiguous.has(row.seq) ? undefined : bySeq.get(row.seq);
    if (row.role === "user") samePrompt = !!old && matchesTranscriptRow(row, old);
    else if (!old || !matchesTranscriptRow(row, old)) samePrompt = false;
    if (!samePrompt || !isVisibleAssistantReply(row) || !old || old.live ||
        old.generationMs == null || !Number.isFinite(old.generationMs) || old.generationMs <= 0 ||
        old.generationOutputTokens == null || old.generationOutputTokens <= 0 ||
        row.generationMs != null || row.generationOutputTokens != null ||
        (row.runId != null && (row.runId !== old.runId || (row.runPhase ?? 0) !== (old.runPhase ?? 0)))) return row;
    // The native transcript may omit the launch provider. Two different
    // qualified ids still identify different models, even with the same slug.
    if (row.model && old.model && row.model !== old.model && row.model !== modelDisplayName(old.model)) return row;
    const saved = parseUsage(row.usage);
    const measured = parseUsage(old.usage);
    if (!saved || !measured || saved.output !== old.generationOutputTokens || measured.output !== saved.output ||
        saved.total !== measured.total || saved.input !== measured.input ||
        saved.cacheRead !== measured.cacheRead || saved.cacheWrite !== measured.cacheWrite ||
        saved.reasoning !== measured.reasoning) return row;
    const restored = { ...row, generationMs: old.generationMs, generationOutputTokens: old.generationOutputTokens };
    markTranscriptRows([restored]);
    return restored;
  });
}

/** The transcript may already include the beginning of a turn observed while
 * its first page was in flight. Compare only a contiguous suffix/prefix, never
 * unrelated equal rows elsewhere in history. Local seq and host clocks differ. */
function mergeFirstPage(history: Message[], live: Message[], priorCount: number): Message[] {
  // An evicted window can still contain the tail of a completed run. Only
  // controls and plans survive from that window; preserve all new arrivals.
  if (priorCount) history = retainMeasuredSpans(history, live.slice(0, priorCount));
  const arrivals = live.filter((m, i) => i >= priorCount || m.planReview || pendingControl(m));
  const joined = joinCodexPatches(history, arrivals, matchesTranscriptRow);
  if (joined) history = joined.messages;
  const tail = joined?.remaining ?? arrivals;
  const incoming = tail.filter(m => !m.planReview && !m.question && !m.grant);
  if (!incoming.length) return appendAfterHistory(history, tail);
  // A compaction marker exists only on disk. Compare the surrounding messages
  // in order, retaining their original positions so we can restore every marker.
  const alreadySaved = (row: Message) => isCompactSummaryRow(row) || joined?.matched.has(row);
  const positions: number[] = [];
  for (let i = 0; i < history.length; i++) {
    if (!alreadySaved(history[i])) positions.push(i);
  }
  let overlap = Math.min(positions.length, incoming.length);
  for (; overlap > 0; overlap--) {
    const start = positions.length - overlap;
    let i = 0;
    while (i < overlap && matchesTranscriptRow(history[positions[start + i]], incoming[i])) i++;
    if (i === overlap) break;
  }
  if (!overlap) return appendAfterHistory(history, tail);
  const start = positions[positions.length - overlap];
  const tentative = isCompactSummaryRow(history[history.length - 1]) &&
    incoming[0].observedTurn != null && incoming.every(m => m.live);
  // Never consume just the thinking or text half of an observed live segment.
  if (tentative && (overlap !== incoming.length || positions.at(-1) !== start + overlap - 1)) {
    return appendAfterHistory(history, tail);
  }
  const merged: Message[] = [];
  let index = start;
  for (const row of tail) {
    if (row.planReview || row.question || row.grant || index === history.length) {
      merged.push(row);
      continue;
    }
    // Keep runtime-only fields (live segments, tool ids) for future patches.
    const saved = history[index++];
    merged.push({ ...saved, ...row, seq: saved.seq });
    while (index < history.length && alreadySaved(history[index])) {
      merged.push(history[index++]);
    }
  }
  const result = appendAfterHistory(history.slice(0, start), merged);
  if (tentative && isCompactSummaryRow(result[result.length - 1])) {
    // The page may be shared by concurrent readers. Scope the association to this merge.
    const marker = { ...result[result.length - 1] };
    result[result.length - 1] = marker;
    rememberReplyOverlap(marker, {
      saved: history.slice(start, start + overlap), live: incoming, distance: history.length - start,
    });
  }
  return result;
}

function restoreSelectors(s: ChatStore, key: string, engine: string, sessionId: string, workspacePath: string) {
  const meta = historyRoute(s, engine, sessionId, workspacePath);
  const curSession = s.bySession[key];
  let bySession = s.bySession;
  if (meta) {
    const needModel = Boolean(meta.model && !curSession?.activeModel);
    // Our own saved selector is also the launch record, independent of
    // whatever name the engine last reported running (#1554).
    const needRequestedModel = Boolean(meta.model && !curSession?.requestedModel);
    const needEffort = Boolean(meta.effort && !curSession?.activeEffort);
    const needProvider = Boolean(meta.provider && !curSession?.activeProvider);
    if (needModel || needRequestedModel || needEffort || needProvider) {
      bySession = {
        ...s.bySession,
        [key]: {
          ...(curSession ?? EMPTY_SESSION),
          ...(needModel ? { activeModel: meta.model } : {}),
          ...(needRequestedModel ? { requestedModel: meta.model } : {}),
          ...(needEffort ? { activeEffort: meta.effort } : {}),
          ...(needProvider ? { activeProvider: meta.provider } : {}),
        },
      };
    }
  }
  return bySession;
}

function activateSession(
  { get, set }: SessionDeps,
  key: string,
  engine: string,
  sessionId: string,
  workspacePath: string,
) {
  const syncEngine = engine !== get().activeEngine;
  if (syncEngine) writeStored(ENGINE_PREF_KEY, engine);
  let shouldDispatchRestored = false;
  set((s) => {
    // The session remembers the model/effort/provider it ran, and our own
    // record is the only place that carries the provider ("agentrouter qunyou/x",
    // while the engine transcript keeps the bare "x"). Fold any missing
    // remembered fields, tab activation, unseen clearing, and restored
    // bookkeeping into ONE store commit so tab switches do not fan out
    // multiple renders.
    const bySession = restoreSelectors(s, key, engine, sessionId, workspacePath);
    // Native sessions read effort/provider from SessionState/database.
    // Strip legacy per-tab fields only when actually present; otherwise
    // preserve the stored tab & openTabs references so the sidebar and
    // tab-strip memos skip rebuilding on every switch.
    const stored = s.openTabs.find((t) =>
      sameTab(t, engine, sessionId, workspacePath),
    );
    const stripLegacy =
      stored !== undefined &&
      (stored.effort !== undefined || stored.provider !== undefined);
    const tab: ActiveSession = stored
      ? stripLegacy
        ? { ...stored, effort: undefined, provider: undefined }
        : stored
      : { engine, sessionId, workspacePath };
    const openTabs = !stored
      ? [...s.openTabs, tab]
      : stripLegacy
        ? s.openTabs.map((t) => (t === stored ? tab : t))
        : s.openTabs;
    if (openTabs !== s.openTabs) persistTabs(openTabs, tab);
    else if (s.active !== tab) persistActiveTab(tab);
    const unseen = key in s.unseen ? omitKey(s.unseen, key) : s.unseen;
    shouldDispatchRestored = !s.restoredSessionKeys[key];
    const restoredSessionKeys = shouldDispatchRestored
      ? { ...s.restoredSessionKeys, [key]: true as const }
      : s.restoredSessionKeys;
    if (
      openTabs === s.openTabs &&
      s.active === tab &&
      unseen === s.unseen &&
      s.activeEngine === engine &&
      bySession === s.bySession &&
      restoredSessionKeys === s.restoredSessionKeys
    ) {
      return {};
    }
    return {
      openTabs,
      active: tab,
      unseen,
      activeEngine: engine,
      ...(bySession !== s.bySession ? { bySession } : {}),
      ...(restoredSessionKeys !== s.restoredSessionKeys
        ? { restoredSessionKeys }
        : {}),
    };
  });
  // A selection restores the session whether or not its messages are
  // already cached (e.g. reopened after a tab close): the hook fires once
  // per frontend lifetime, before any load.
  if (shouldDispatchRestored) {
    dispatchSessionRestored({ ...sessionLifecycleBase(get, { engine, sessionId, workspacePath }), sessionId });
  }
  emitSessionActivated(
    engine,
    sessionId,
    sessionSelection(get(), engine, sessionId, workspacePath),
  );
}

function mergeReviews(s: ChatStore, key: string, plans: PlanReview[] | null): Partial<ChatStore> {
  const cur = s.bySession[key];
  if (!cur) return {};
  const reviews = [...(plans ?? []), ...(s.pendingPlanReviewsByKey[key] ?? [])];
  if (!reviews.length) return {};
  // History must not insert a settled card between two deltas of a
  // growing Markdown row. Both thinking and assistant can be live.
  let end = cur.messages.length;
  while (end && cur.messages[end - 1].live) end--;
  const settled = end === cur.messages.length ? cur.messages : cur.messages.slice(0, end);
  const merged = mergePlanReviewHistory(settled, reviews);
  if (!merged) return {};
  const messages = appendAfterHistory(merged, cur.messages.slice(end));
  return {
    bySession: { ...s.bySession, [key]: { ...cur, messages } },
    pendingPlanReviewsByKey: updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, planReviewsIn(messages), cur.planReviewResume),
  };
}

interface RunChecks {
  isInterrupting: (id: string) => boolean;
  settleOrphanedRuns: typeof import("./engine-events").settleOrphanedRuns;
}

/** Initial loads, older pages and explicit refreshes share one sequence.
 * A superseded read must not even clear the newer owner's loading state. */
export class SessionHistory {
  private historyReloadId = 0;

  constructor(
    private readonly deps: SessionDeps,
    private readonly status: SubagentStatusRefresh,
    private readonly runs: RunChecks,
  ) {}

  private sourceStillCurrent(session: SessionMeta): boolean {
    const { get, set } = this.deps;
    const { engine, sessionId, workspacePath } = session;
    const listed = historyRoute(get(), engine, sessionId, workspacePath);
    if (listed ? matchesHistorySource(listed, session)
      : !get().sessions.some(row => row.engine === engine && row.sessionId === sessionId)) return true;
    set({ actionError: i18n.t("chat.exportMarkdown.sourceError") });
    return false;
  }

  private ownsRead(key: string, id: number, source?: SessionMeta): boolean {
    const { get, set } = this.deps;
    if (get().bySession[key]?.historyReadId !== id || get().archivedSessionKeys[key]) return false;
    if (!source || this.sourceStillCurrent(source)) return true;
    patchSession(set, key, { loading: false, historyReadId: undefined, historyReceipts: undefined });
    return false;
  }

  /** Both explicit refresh and navigation can rebind a shared engine/ID
   * key. Never move the previous owner's unsent work to that new source. */
  private bindSource(key: string, source: SessionMeta) {
    const { get, set } = this.deps;
    const state = get();
    const conflict = sourceConflict(state, key, source);
    if (conflict) {
      set({ actionError: i18n.t(conflict) });
      return false;
    }
    const cached = state.bySession[key];
    if (cached && !matchesHistorySource(source, cached.historySource)) {
      this.status.cancelStatusRefresh(key);
      set(s => ({
        bySession: { ...s.bySession, [key]: { ...EMPTY_SESSION, historySource: source } },
        // A picker or paste may still be in progress for the old owner.
        ...dropComposerState(s, [key]),
      }));
    }
    return true;
  }

  readonly selectSession: ChatStore["selectSession"] = async (engine, sessionId, requestedWorkspace) => {
    const { get, set, loadHistoryPage } = this.deps;
    const workspacePath = windowsAgyWorkspace(
      { engine, sessionId, workspacePath: requestedWorkspace },
      get().sessions,
    );
    const key = sessionKey(engine, sessionId, workspacePath);
    const state = get();
    const sameId = (row: Pick<ActiveSession, "engine" | "sessionId">) =>
      row.engine === engine && row.sessionId === sessionId;
    const rows = state.sessions.filter(row => sameId(row) && row.workspacePath === workspacePath);
    const source = rows[0] ?? historyRoute(state, engine, sessionId, workspacePath);
    const cached = state.bySession[key];
    const previous = cached?.historySource;
    if (rows.length > 1 || (!source && (previous?.remote || (previous && previous.workspacePath !== workspacePath) ||
        state.sessions.some(sameId) || state.openTabs.some(tab => sameId(tab) && tab.workspacePath !== workspacePath)))) {
      set({ actionError: i18n.t("chat.exportMarkdown.sourceError") });
      return;
    }
    if (source && !this.bindSource(key, source)) return;
    activateSession(this.deps, key, engine, sessionId, workspacePath);
    const existing = get().bySession[key];
    // A follow-up can resume after its original transcript was evicted.
    // Defer the missing page until the next idle selection, so a disk
    // snapshot cannot overwrite live chunks.
    if (existing?.loading || (existing?.historyEvicted && existing.streaming)) return;
    if (existing && !existing.historyEvicted && existing.messages.length > 0) {
      void this.status.refreshSubagentStatus(key);
      return;
    }
    const reopened = get().pendingPlanReviewsByKey[key]?.find((review) => review.status === "deferred");
    const readId = ++this.historyReloadId;
    patchSession(set, key, {
      loading: true,
      historySource: source ?? cached?.historySource ?? { workspacePath },
      error: null,
      historyReadId: readId,
      ...(reopened && { planReviewResume: `${reopened.planId}:${reopened.revision}` }),
    });
    // 并行取计划审批历史:失败静默降级为无历史计划,绝不阻塞会话加载。
    const plansPromise = ipc
      .listPlanReviews(engine, sessionId)
      .catch(() => null);
    try {
      const page = await loadHistoryPage(engine, sessionId, workspacePath, 100, undefined, source);
      if (!this.ownsRead(key, readId, source)) return;
      const current = get().bySession[key];
      const history = applyHistoryReceipts(page.messages, current.historyReceipts);
      markTranscriptRows(history);
      markTranscriptRows(page.subagentHistory);
      const pending = drainPending(key);
      const liveMessages = applyPendingStream(current, pending);
      patchSession(set, key, {
        messages: mergeFirstPage(history, liveMessages, existing?.messages.length ?? 0),
        historyReceipts: undefined,
        historyEvicted: false,
        recoverEarlyHistory: undefined,
        subagentHistory: page.subagentHistory,
        nextBefore: page.nextBefore,
        loading: false,
        // A late snapshot must not replace a newer live error or usage report.
        usage: current.usage !== (existing?.usage ?? null) ||
          current.settledRunIds !== existing?.settledRunIds
          ? current.usage
          : historyOccupancy(page.messages, page.latestUsage, current.usage),
      });
      this.status.armStatusRetry(key);
      // 历史页应用后再并入计划卡片(按 planId+revision 去重;活跃等待点
      // 可否恢复由后端状态保证,前端只按 record.status 渲染)。
      const plans = await plansPromise;
      if (!this.ownsRead(key, readId, source)) return;
      set((s) => mergeReviews(s, key, plans));
    } catch (error) {
      if (this.ownsRead(key, readId, source)) {
        patchSession(set, key, { loading: false, historyReceipts: undefined, error: get().bySession[key].error ?? String(error) });
      }
    }
  };

  private unchanged(key: string, snapshot: SessionState) {
    const { get } = this.deps;
    const current = get().bySession[key];
    return current && current.historyReloadId === snapshot.historyReloadId && !get().archivedSessionKeys[key] &&
      !get().streamingByKey[key] && !current.streaming &&
      current.historySource === snapshot.historySource && current.messages === snapshot.messages &&
      current.settledRunIds === snapshot.settledRunIds;
  }

  private commitReload(
    key: string,
    session: SessionMeta,
    snapshot: SessionState,
    history: Message[],
    plans: PlanReview[] | null,
    latestUsage: unknown,
    before: number | null,
    subagentHistory: Message[],
  ) {
    const { set, get } = this.deps;
    const reviews = plans ?? [...planReviewsIn(snapshot.messages), ...(get().pendingPlanReviewsByKey[key] ?? [])];
    const messages = appendAfterHistory(
      mergePlanReviewHistory(history, reviews) ?? history,
      snapshot.messages.filter(pendingControl),
    );
    set((s) => {
      const cur = s.bySession[key];
      // A newer occupancy report can arrive without a message change.
      const usage = cur.usage !== snapshot.usage
        ? cur.usage
        : historyOccupancy(messages, latestUsage, snapshot.usage);
      return {
        bySession: {
          ...s.bySession,
          [key]: {
            ...cur, messages, subagentHistory, nextBefore: before, usage, turnUsage: null,
            historySource: session,
            loading: false, historyEvicted: false, recoverEarlyHistory: undefined, historyReceipts: undefined,
          },
        },
        pendingPlanReviewsByKey: updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, planReviewsIn(messages), cur.planReviewResume),
      };
    });
  }

  private beginReload(key: string, session: SessionMeta, onAccepted?: () => void) {
    const { set, get } = this.deps;
    if (!this.sourceStillCurrent(session) || !this.bindSource(key, session)) return;
    const existing = get().bySession[key];
    if (existing?.historyReloadId != null) {
      onAccepted?.();
      return;
    }
    // Supersede a first-page or older-page read by taking its ownership.
    // Include the requested older page in the new window. Its original
    // response can no longer prepend stale rows after this refresh.
    const extra = existing?.loading && existing.nextBefore != null ? 100 : 0;
    // A status append replaces `messages`, which would make every `unchanged`
    // check below fail and drop this refresh without any feedback.
    this.status.cancelStatusRefresh(key);
    patchSession(set, key, {
      // onAccepted may synchronously select this session. It must see the
      // owner now, or it will supersede a first remote refresh with a second read.
      loading: true, historySource: session, historyReadId: undefined, historyReloadId: ++this.historyReloadId,
      // Recovering missing deltas must not dismiss the terminal error.
      error: existing?.recoverEarlyHistory ? existing.error : null,
    });
    set({ actionError: null });
    const snapshot = get().bySession[key];
    onAccepted?.();
    return { snapshot, extra };
  }

  readonly reloadSession: ChatStore["reloadSession"] = async (session, options) => {
    const { get, set, loadHistoryPage } = this.deps;
    const { engine, sessionId, workspacePath } = session;
    const key = sessionKey(engine, sessionId, workspacePath);
    const isRunning = () => Boolean(get().streamingByKey[key] || get().bySession[key]?.streaming);
    if (get().archivedSessionKeys[key]) return;
    if (session.remote && !session.remotePath?.trim()) {
      set({ actionError: i18n.t("chat.remoteSessionReloadPathMissing") });
      return;
    }
    cancelRefreshCheck(key);
    // A delayed completion may already have lowered both UI flags. The
    // pending launch and the routed IDs remain authoritative in that case.
    const ids = routedRunsFor(key);
    const blocked = () => hasUnackedSend(key) ||
      ids.some(id => stoppingRuns.has(id) || this.runs.isInterrupting(id));
    const refuse = () => set({ actionError: i18n.t("chat.sessionRefreshRunning") });
    if (blocked() || (!ids.length && isRunning())) return refuse();
    if (ids.length) {
      const check = beginRefreshCheck(key);
      const wanted = () => check.current() && !get().archivedSessionKeys[key];
      try {
        const live = await ipc.liveRuns(ids);
        if (!wanted()) return;
        if (live.length || check.dirty || blocked()) return refuse();
        // An automatic sweep may already have taken some of the IDs.
        // Keep settlement and the history snapshot in this same turn:
        // an extra await here can lose a whole resumed reply.
        this.runs.settleOrphanedRuns(set, ids.filter(id => runRouting.get(id) === key).map(id => [id, key]));
        if (!wanted()) return;
        if (check.dirty || blocked() || isRunning()) return refuse();
      } catch (error) {
        if (wanted()) set({ actionError: i18n.t("chat.sessionRefreshCheckFailed", { error: errorText(error) }) });
        return;
      } finally {
        check.finish();
      }
    }
    const reload = this.beginReload(key, session, options?.onAccepted);
    if (!reload) return;
    const { snapshot, extra } = reload;
    const plansPromise = ipc.listPlanReviews(engine, sessionId).catch(() => null);
    const unchanged = () => this.unchanged(key, snapshot) && this.sourceStillCurrent(session);
    try {
      // Keep the already-visible history window, including more than one native page.
      let remaining = Math.max(100, snapshot.messages.length + extra);
      let before: number | null = null;
      let subagentHistory = snapshot.subagentHistory;
      let latestUsage: unknown = null;
      const pages = [];
      do {
        const page = await loadHistoryPage(engine, sessionId, workspacePath, Math.min(500, remaining), before, session, pages.length === 0);
        if (!unchanged()) return;
        markTranscriptRows(page.messages);
        markTranscriptRows(page.subagentHistory);
        if (pages.length === 0) latestUsage = page.latestUsage ?? null;
        pages.push(page.messages);
        remaining -= page.messages.length;
        before = page.nextBefore;
        subagentHistory = page.subagentHistory;
        if (page.messages.length === 0) break;
      } while (remaining > 0 && before !== null);
      const messages = retainMeasuredSpans(pages.reverse().flat(), snapshot.messages);
      const plans = await plansPromise;
      if (!unchanged()) return;
      this.commitReload(key, session, snapshot, messages, plans, latestUsage, before, subagentHistory);
    } catch (error) {
      if (unchanged()) set({ actionError: i18n.t("chat.sessionRefreshFailed", { error: errorText(error) }) });
    } finally {
      // Deleted/archived entries must not be recreated by a late completion.
      if (get().bySession[key]?.historyReloadId === snapshot.historyReloadId) {
        patchSession(set, key, { loading: false, historyReloadId: undefined });
        // A failed reload keeps the previous window, which can still have
        // running agents just like a successfully refreshed window.
        this.status.armStatusRetry(key);
      }
    }
  };

  readonly loadEarlier: ChatStore["loadEarlier"] = async (key) => {
    const { get, set, loadHistoryPage } = this.deps;
    const { active, bySession, openTabs } = get();
    // 分屏里每格各自向上加载历史：不带 key 时仍按激活会话。
    const targetKey =
      key ??
      (active
        ? sessionKey(active.engine, active.sessionId, active.workspacePath)
        : "");
    if (!targetKey) return;
    const tab = openTabs.find(
      (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === targetKey,
    );
    if (!tab?.sessionId) return;
    const state = bySession[targetKey];
    if (!state?.nextBefore || state.loading) return;
    const source = historyRoute(get(), tab.engine, tab.sessionId, tab.workspacePath);
    if (source ? !matchesHistorySource(source, state.historySource) : state.historySource?.remote) {
      set({ actionError: i18n.t("chat.exportMarkdown.sourceError") });
      return;
    }
    const readId = state.historyReadId ?? ++this.historyReloadId;
    patchSession(set, targetKey, { loading: true, historyReadId: readId });
    try {
      const page = await loadHistoryPage(
        tab.engine,
        tab.sessionId,
        tab.workspacePath,
        100,
        state.nextBefore,
        source,
      );
      if (!this.ownsRead(targetKey, readId, source)) return;
      const current = get().bySession[targetKey];
      const history = applyHistoryReceipts(page.messages, current.historyReceipts);
      markTranscriptRows(history);
      markTranscriptRows(page.subagentHistory);
      patchSession(set, targetKey, {
        messages: [...history, ...current.messages],
        historyReceipts: undefined,
        nextBefore: page.nextBefore,
        subagentHistory: page.subagentHistory,
        loading: false,
      });
    } catch {
      if (this.ownsRead(targetKey, readId, source)) patchSession(set, targetKey, { loading: false, historyReceipts: undefined });
    }
  };
}

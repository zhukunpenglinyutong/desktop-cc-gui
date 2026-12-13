import type {
  Message,
  PlanReview,
  PlanReviewStatus,
} from "@/lib/ipc";
import type { ChatStore } from "./types";

type PendingPlanReviews = ChatStore["pendingPlanReviewsByKey"];

/**
 * Plan preview & approval cards (P2 unified UI): the backend emits typed
 * plan events (plan_draft / plan_review / plan_review_settled) and owns the
 * approval fact source (plan_review table + CAS). The store keeps one
 * timeline row per planId+revision so history stays reviewable after the
 * run ends; the dock acts only on the latest actionable record.
 *
 * A decision submit is planId + expectedRevision + decision + optional
 * feedback — native RPC methods, paths and approval tokens never leave the
 * backend, so the record carries no reply context the UI could misuse.
 */

declare module "@/lib/ipc" {
  interface Message {
    /** Plan-approval card state (role "plan_review"): keyed by
     *  planId+revision. Ephemeral UI — not part of the CLI transcript. */
    planReview?: PlanReview;
  }
}

/** Timeline role for plan cards. */
export const PLAN_REVIEW_ROLE = "plan_review";

/** Statuses where the user can still (re-)submit a decision. `submitting`
 *  is included so the dock stays mounted (disabled) while a submit flies. */
const PLAN_ACTIONABLE: readonly PlanReviewStatus[] = [
  "awaiting_review",
  "submitting",
  "deferred",
];

/** Terminal statuses a late plan_review event must never resurrect into an
 *  approvable card (a settled decision is final for that revision). */
const PLAN_TERMINAL: readonly PlanReviewStatus[] = [
  "approved",
  "changes_requested",
  "cancelled",
  "expired",
  "superseded",
];

export function isPlanActionable(status: PlanReviewStatus): boolean {
  return PLAN_ACTIONABLE.includes(status);
}

/** Whether the approval dock is open for this revision. */
export function isPlanReviewPending(record: PlanReview | undefined, resume?: string | null): boolean {
  if (!record || !isPlanActionable(record.status)) return false;
  return record.status !== "deferred" || resume === `${record.planId}:${record.revision}`;
}

export function isPlanTerminal(status: PlanReviewStatus): boolean {
  return PLAN_TERMINAL.includes(status);
}

/** Locate the row owning one plan revision; -1 when it was never rendered. */
export function findPlanMessage(
  messages: Message[],
  planId: string,
  revision: number,
): number {
  return messages.findIndex(
    (m) =>
      m.planReview?.planId === planId && m.planReview.revision === revision,
  );
}

/** Locate the streaming draft row for a plan (revision 0, status draft). */
function findDraftMessage(messages: Message[], planId: string, runId: PlanReview["runId"]): number {
  return messages.findIndex(
    (m) =>
      m.planReview?.planId === planId && m.planReview.status === "draft" && m.planReview.runId === runId,
  );
}

/** Row text: the card is not a chat bubble, but search and the anchor rail
 *  read `text`, so carry the title (or a bounded first content line). */
function planRowText(record: PlanReview): string {
  if (record.title.trim()) return record.title.trim();
  return record.content.replace(/\s+/g, " ").trim().slice(0, 80);
}

/** Mark every still-open older revision of the same plan superseded by the
 *  revision that just became current (PRD: a new version must be approved
 *  again; only the latest complete version is actionable). */
function supersedeOlderRevisions(
  messages: Message[],
  planId: string,
  revision: number,
): Message[] {
  return messages.map((m) => {
    const cur = m.planReview;
    if (!cur || cur.planId !== planId || cur.revision >= revision) return m;
    // Drafts have no revision yet. Only their own run can upgrade them.
    if (!isPlanActionable(cur.status)) return m;
    return {
      ...m,
      planReview: {
        ...cur,
        status: "superseded" as const,
        supersededBy: revision,
      },
    };
  });
}

export interface PlanDraftInput {
  planId: string;
  text: string;
  /** true = the event carries the full draft so far, not an increment. */
  replace: boolean;
  engine: string;
  sessionId: string | null;
  runId: string;
  ts: number;
}

/** Insert or grow the draft card for a plan_draft event. Drafts are
 *  previews only: complete=false keeps every approve path disabled until a
 *  full plan_review record arrives. Returns null when nothing changed. */
export function applyPlanDraft(
  messages: Message[],
  input: PlanDraftInput,
): Message[] | null {
  const idx = findDraftMessage(messages, input.planId, input.runId);
  if (idx >= 0) {
    const cur = messages[idx].planReview!;
    const content = input.replace ? input.text : cur.content + input.text;
    if (content === cur.content) return null;
    const record: PlanReview = {
      ...cur,
      content,
      updatedAt: input.ts,
    };
    const next = messages.slice();
    next[idx] = { ...messages[idx], text: planRowText(record), planReview: record };
    return next;
  }
  const record: PlanReview = {
    planId: input.planId,
    engine: input.engine,
    sessionId: input.sessionId ?? "",
    workspacePath: "",
    runId: input.runId,
    revision: 0,
    title: "",
    content: input.text,
    contentHash: "",
    complete: false,
    reviewKind: "native_request",
    nativePlanId: null,
    execPermission: "",
    status: "draft",
    execution: "not_started",
    decisionIntentAt: null,
    appliedAt: null,
    createdAt: input.ts,
    updatedAt: input.ts,
    supersededBy: null,
  };
  return [
    ...messages,
    {
      role: PLAN_REVIEW_ROLE,
      text: planRowText(record),
      ts: new Date(input.ts).toISOString(),
      seq: messages.length ? messages[messages.length - 1].seq + 1 : 1,
      planReview: record,
    },
  ];
}

/** Apply a full plan_review record: upgrade the draft row in place, update
 *  the same-revision row, or append a new revision (superseding older open
 *  ones). A terminal row is never resurrected by a late duplicate. */
export function applyPlanReview(
  messages: Message[],
  record: PlanReview,
): Message[] | null {
  // A delayed snapshot or live replay can precede a newer row already on
  // screen. Keep its terminal history, but never reopen an obsolete decision.
  if (isPlanActionable(record.status) && messages.some(({ planReview }) =>
    planReview?.planId === record.planId && planReview.revision > record.revision,
  )) return null;
  const same = findPlanMessage(messages, record.planId, record.revision);
  if (same >= 0) {
    const cur = messages[same].planReview!;
    if (isPlanTerminal(cur.status) && !isPlanTerminal(record.status)) {
      return null;
    }
    const next = supersedeOlderRevisions(
      messages,
      record.planId,
      record.revision,
    );
    next[same] = { ...next[same], text: planRowText(record), planReview: record };
    return next;
  }
  const draft = findDraftMessage(messages, record.planId, record.runId);
  const base = supersedeOlderRevisions(
    messages,
    record.planId,
    record.revision,
  );
  if (draft >= 0) {
    // The draft row keeps its timeline position: preview becomes the card.
    base[draft] = {
      ...base[draft],
      text: planRowText(record),
      planReview: record,
    };
    return base;
  }
  return [
    ...base,
    {
      role: PLAN_REVIEW_ROLE,
      text: planRowText(record),
      ts: new Date(record.updatedAt || Date.now()).toISOString(),
      seq: messages.length ? messages[messages.length - 1].seq + 1 : 1,
      planReview: record,
    },
  ];
}

/** Merge persisted plan records into a restored session's message list
 *  (history first-page load). One row per planId+revision; rows a live
 *  event already rendered win by identity. Records are merged oldest
 *  revision first so the supersede pass cannot demote a newer revision
 *  regardless of backend list ordering. Status renders as recorded — an
 *  awaiting row from a dead run is the backend's expire job, not ours. */
export function mergePlanReviewHistory(
  messages: Message[],
  records: PlanReview[],
): Message[] | null {
  let next = messages;
  let changed = false;
  const sorted = [...records].sort(
    (a, b) => a.planId.localeCompare(b.planId) || a.revision - b.revision,
  );
  for (const record of sorted) {
    if (findPlanMessage(next, record.planId, record.revision) >= 0) continue;
    const applied = applyPlanReview(next, record);
    if (applied) {
      next = applied;
      changed = true;
    }
  }
  return changed ? next : null;
}

export function planReviewsIn(messages: Message[]): PlanReview[] {
  return messages.flatMap((message) => message.planReview ? [message.planReview] : []);
}

/** Project plan transitions onto the sidebar, even when the timeline has
 *  been evicted. Keep only the current pending revision of each plan. */
export function updatePendingPlanReviews(
  index: PendingPlanReviews,
  key: string,
  records: readonly PlanReview[],
  resume: string | null,
): PendingPlanReviews {
  const previous = index[key] ?? [];
  const pending = new Map(previous.map((record) => [record.planId, record]));
  for (const record of records) {
    const current = pending.get(record.planId);
    if (current && current.revision > record.revision) continue;
    if (isPlanReviewPending(record, resume)) pending.set(record.planId, record);
    else pending.delete(record.planId);
  }
  const next = [...pending.values()];
  if (next.length === previous.length && next.every((record, i) => record === previous[i])) return index;
  if (next.length) return { ...index, [key]: next };
  return withoutPendingPlanReviews(index, [key]);
}

export function withoutPendingPlanReviews(index: PendingPlanReviews, keys: Iterable<string>): PendingPlanReviews {
  let next = index;
  for (const key of keys) {
    if (!next[key]) continue;
    if (next === index) next = { ...index };
    delete next[key];
  }
  return next;
}

export function movePendingPlanReviews(index: PendingPlanReviews, from: string, to: string): PendingPlanReviews {
  if (from === to || !index[from]) return index;
  const { [from]: moved, ...rest } = index;
  const target = rest[to] ?? [];
  return {
    ...rest,
    [to]: [
      ...target.filter((record) => !moved.some((item) => item.planId === record.planId && item.revision > record.revision)),
      ...moved.filter((record) => !target.some((item) => item.planId === record.planId && item.revision >= record.revision)),
    ],
  };
}

/** Patch one plan card by identity; shared by the settled handler and the
 *  respond action (optimistic submitting / backend-truth replacement). */
export function patchPlanReview(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  key: string,
  planId: string,
  revision: number,
  patch: (record: PlanReview) => PlanReview,
  closeResume = false,
) {
  set((s) => {
    const cur = s.bySession[key];
    const idx = cur ? findPlanMessage(cur.messages, planId, revision) : -1;
    const record = cur?.messages[idx]?.planReview ?? s.pendingPlanReviewsByKey[key]?.find(
      (item) => item.planId === planId && item.revision === revision,
    );
    if (!record) return {};
    const replacement = patch(record);
    const resume = cur?.planReviewResume ?? null;
    const planReviewResume = closeResume && resume === `${planId}:${revision}` ? null : resume;
    if (record === replacement && resume === planReviewResume) return {};
    const pendingPlanReviewsByKey = updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, [replacement], planReviewResume);
    if (!cur) return { pendingPlanReviewsByKey };
    let messages = cur.messages;
    if (idx >= 0 && record !== replacement) {
      messages = messages.slice();
      messages[idx] = { ...messages[idx], planReview: replacement };
    } else if (idx < 0) {
      // Live decisions take precedence over a reopened tab's in-flight history read.
      messages = applyPlanReview(messages, replacement) ?? messages;
    }
    return {
      bySession: { ...s.bySession, [key]: { ...cur, messages, planReviewResume } },
      pendingPlanReviewsByKey,
    };
  });
}

import { ipc, type Message, type QuestionSpec } from "@/lib/ipc";
import type { PlanReview, PlanReviewStatus } from "@/lib/ipc";
import { applyPlanDraft, applyPlanReview, patchPlanReview, updatePendingPlanReviews } from "./plan-review";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { planRevisionStatus } from "./turn-notice";
import { EMPTY_SESSION, applyPendingStream, drainPending, patchSession, settleLiveRows } from "./stream";
import type { ChatStore } from "../store";
import {
  ASK_OTHER_OPTION,
  askLoops,
  declaredMulti,
  openAskLoop,
  parseAskFrame,
  takeAskEditor,
  type AskLoop,
} from "./ask-loop";
import type { ChatEngineEvent, EngineEventDeps, EventNotifications } from "./engine-events";

/** Patch the grant state of one card row, located by its message seq. */
export function patchGrantBySeq(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  key: string,
  seq: number,
  patch: (grant: NonNullable<Message["grant"]>) => NonNullable<Message["grant"]>,
) {
  set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    let changed = false;
    const messages = cur.messages.map((m) => {
      if ((m.actionSeq ?? m.seq) !== seq || m.role !== "grant" || !m.grant) return m;
      changed = true;
      return { ...m, grant: patch(m.grant) };
    });
    if (!changed) return {};
    return { bySession: { ...s.bySession, [key]: { ...cur, messages } } };
  });
}

/** Control-protocol request IDs are scoped to the run that issued them. */
export function patchQuestionByRequestId(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  key: string,
  runId: string,
  requestId: string,
  patch: (question: NonNullable<Message["question"]>) => NonNullable<Message["question"]>,
) {
  set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    let changed = false;
    const messages = cur.messages.map((m) => {
      const question = m.question;
      if (m.role !== "question" || question?.runId !== runId || question.requestId !== requestId) return m;
      const next = patch(question);
      if (next === question) return m;
      changed = true;
      return { ...m, question: next };
    });
    if (!changed) return {};
    return { bySession: { ...s.bySession, [key]: { ...cur, messages } } };
  });
}

/** Patch a question card by its row seq: a multi-select round keeps one card
 * across the fresh request ids the CLI re-asks it with. */
export function patchQuestionBySeq(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  key: string,
  seq: number,
  patch: (question: NonNullable<Message["question"]>) => NonNullable<Message["question"]>,
) {
  set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    let changed = false;
    const messages = cur.messages.map((m) => {
      if ((m.actionSeq ?? m.seq) !== seq || m.role !== "question" || !m.question) return m;
      changed = true;
      return { ...m, question: patch(m.question) };
    });
    if (!changed) return {};
    return { bySession: { ...s.bySession, [key]: { ...cur, messages } } };
  });
}

/** A permission denial arrives mid-turn (tool_result) and again in the
 * final result's permission_denials; one card per denied path. The card is
 * the actionable surface: grant → next launch gets --add-dir. */
export function onPermissionDenied(
  notices: EventNotifications,
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const data = event.data as {
    tool?: string | null;
    path?: string | null;
    message?: string;
    toolUseId?: string | null;
  };
  const path = data.path?.trim() || null;
  const message = (data.message ?? "").trim();
  const toolUseId = data.toolUseId?.trim() || null;
  let rowSeq = -1;
  updateLiveMessages(deps, key, event, (messages) => {
    // The result line repeats the turn's denials, and its copy can disagree
    // with the mid-turn one on path and text (e.g. a path scraped from the
    // error text vs none in the tool input): the same call id is the same
    // denial, even on a card the user already declined.
    const dup = messages.some(
      (m) =>
        m.role === "grant" &&
        ((toolUseId !== null && m.grant?.toolUseId === toolUseId) ||
          ((path ? m.path === path : m.text === message) && m.grant?.status !== "declined")),
    );
    if (dup) return null;
    rowSeq = (messages.at(-1)?.seq ?? 0) + 1;
    return [...messages, {
      seq: rowSeq,
      role: "grant",
      text: message,
      path,
      ts: new Date().toISOString(),
      grant: { status: "pending", toolUseId },
    }];
  });
  // Preview the directory a grant would cover; failure is non-fatal — the
  // backend re-resolves inside grant_root.
  if (path && rowSeq > 0) {
    void ipc
      .grantScope(path)
      .then((dir) =>
        patchGrantBySeq(deps.set, key, rowSeq, (grant) => ({ ...grant, dir })),
      )
      .catch(() => {});
  }
  if (rowSeq > 0) {
    void notices.notifyPermissionRequest(key, path ?? "", message || data.tool?.trim() || "");
  }
}

/** End a multi-select round through the CLI's free-form row: the only answer
 * that both stops the re-ask loop and reaches the formatted result. */
function sendAskTerminator(loop: AskLoop, key: string, deps: EngineEventDeps) {
  void ipc
    .answerQuestion(loop.runId, loop.requestId, { [loop.base]: ASK_OTHER_OPTION })
    .catch((error) => patchSession(deps.set, key, { error: errorText(error) }));
}

const ACP_PERMISSION_KIND_I18N: Record<string, string> = {
  allow_once: "chat.ompPermissionAllowOnce",
  allow_always: "chat.ompPermissionAllowAlways",
  reject_once: "chat.ompPermissionRejectOnce",
  reject_always: "chat.ompPermissionRejectAlways",
};

interface AcpPermissionMeta {
  kinds?: Record<string, string>;
  brand?: string;
}

function localizeAcpPermissionQuestions(
  questions: QuestionSpec[],
  ompAcpPermission?: AcpPermissionMeta,
  minimaxAcp?: AcpPermissionMeta,
): QuestionSpec[] {
  const meta = ompAcpPermission ?? minimaxAcp;
  if (!meta) return questions;
  const kinds = meta.kinds ?? {};
  const isMiniMaxFamily = Boolean(minimaxAcp && !ompAcpPermission);
  return questions.map((q) => {
    const brand = meta.brand?.trim() || q.header?.trim() || "Agent";
    const fallbackTitle = ompAcpPermission
      ? i18n.t("chat.ompPermissionFallbackTitle")
      : i18n.t("chat.acpPermissionFallbackTitle", { brand });
    return {
      ...q,
      ...(isMiniMaxFamily ? { allowOther: false } : {}),
      question: q.question.trim() ? q.question : fallbackTitle,
      options: (q.options ?? []).map((opt) => {
        if (opt.description) return opt;
        const kindKey = kinds[opt.value ?? ""] ?? kinds[opt.label] ?? "";
        const key = ACP_PERMISSION_KIND_I18N[kindKey];
        return key ? { ...opt, description: i18n.t(key) } : opt;
      }),
    };
  });
}

function onToolPermission(
  notices: EventNotifications,
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
  requestId: string,
  permission: NonNullable<NonNullable<Message["question"]>["permission"]>,
  toolUseId?: string | null,
) {
  const { toolName, input } = permission;
  if (!toolName || !input || typeof input !== "object" || Array.isArray(input)) return;
  if (event.engine === "codex") {
    if (!["commandExecution", "fileChange", "permissions"].includes(toolName)) return;
  } else if (event.engine !== "claude") return;
  // Codex grants an additional permissions profile for the turn. Its command
  // and file decisions, like Claude tool approvals, cover a single request.
  const turnGrant = event.engine === "codex" && toolName === "permissions";
  let added = false;
  updateLiveMessages(deps, key, event, (messages) => {
    if (messages.some((m) => m.question?.runId === event.runId &&
      m.question.requestId === requestId)) return null;
    added = true;
    return [...messages, {
      seq: (messages.at(-1)?.seq ?? 0) + 1,
      role: "question",
      text: toolName,
      ts: new Date().toISOString(),
      question: {
        runId: event.runId,
        requestId,
        toolUseId,
        permission: turnGrant ? { toolName, input, scope: "turn" } : { toolName, input },
        questions: [],
        status: "pending",
      },
    }];
  });
  if (added) void notices.notifyQuestion(key, toolName);
}

interface QuestionData {
  requestId?: string;
  toolUseId?: string | null;
  input?: {
    questions?: QuestionSpec[];
    extui?: { method?: string };
    ompAcpPermission?: AcpPermissionMeta;
    minimaxAcp?: AcpPermissionMeta;
  };
  permission?: NonNullable<Message["question"]>["permission"];
}

export function onQuestion(
  notices: EventNotifications,
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const data = event.data as QuestionData;
  const requestId = data.requestId?.trim();
  const permission = data.permission;
  if (!requestId) return;
  if (permission) {
    onToolPermission(notices, event, key, deps, requestId, permission, data.toolUseId);
    return;
  }
  const rawQuestions = data.input?.questions;
  if (!Array.isArray(rawQuestions) || rawQuestions.length === 0) return;
  const ompPermission = data.input?.ompAcpPermission;
  const minimaxPermission = data.input?.minimaxAcp;
  const acpPermission = ompPermission ?? minimaxPermission;
  const questions = localizeAcpPermissionQuestions(
    rawQuestions,
    ompPermission,
    minimaxPermission,
  );
  const method = data.input?.extui?.method;
  // The CLI's free-form editor, opened by a multi-select submit: the picked
  // labels travel as its text, so it must not surface as another card.
  const editing = method === "editor" || method === "input" ? takeAskEditor(key, event.runId) : undefined;
  if (editing) {
    void ipc
      .answerQuestion(editing.runId, requestId, { [editing.base]: editing.text })
      .catch((error) => patchSession(deps.set, key, { error: errorText(error) }));
    return;
  }
  const spec = questions[0];
  if (!spec) return;
  const frame = parseAskFrame(spec.question, spec.options ?? []);
  // An rpc select frame carries no checkbox state: its question is multi-select
  // when the ask tool declared it so, or once the CLI reports a selection.
  const rpc = method === "select";
  // The CLI re-asks a multi-select question with a fresh request id after every
  // answer, so those frames resume the card the round already owns.
  const loop = askLoops.get(key);
  if (rpc && loop?.runId === event.runId && loop.base === frame.base) {
    if (loop.phase === "sent") {
      // It re-asked because the editor answer was lost: re-arm and re-send.
      loop.requestId = requestId;
      sendAskTerminator(loop, key, deps);
      return;
    }
    patchQuestionBySeq(deps.set, key, loop.seq, (question) => ({
      ...question,
      requestId,
      // Same shape as a fresh card: the CLI's runtime rows are not options.
      questions: rpc && questions.length === 1
        ? [{ ...spec, multiSelect: true, options: frame.options }]
        : questions,
      ...(question.status === "pending" ? {} : { status: "pending" as const }),
    }));
    return;
  }
  const multi = rpc
    ? frame.selectedCount !== null ||
      declaredMulti(deps.get().bySession[key]?.messages ?? [], frame)
    : spec.multiSelect === true;
  let rowSeq = -1;
  updateLiveMessages(deps, key, event, (messages) => {
    // A replayed frame (initialize re-arm) must not double-render the card.
    const dup = messages.some(
      (m) => m.role === "question" && m.question?.runId === event.runId && m.question.requestId === requestId,
    );
    if (dup) return null;
    rowSeq = (messages.at(-1)?.seq ?? 0) + 1;
    return [...messages, {
      seq: rowSeq,
      role: "question",
      text: spec.question ?? "",
      ts: new Date().toISOString(),
      question: {
        requestId,
        runId: event.runId,
        toolUseId: data.toolUseId ?? null,
        ...(acpPermission && { kind: "permission" as const }),
        // The CLI's runtime rows (free-form Other, done) are not the
        // question's options: the card answers through the round.
        questions: rpc && questions.length === 1
          ? [{ ...spec, multiSelect: multi, options: frame.options }]
          : questions,
        status: "pending",
      },
    }];
  });
  if (rowSeq > 0 && rpc && multi) {
    openAskLoop(key, { base: frame.base, seq: rowSeq, requestId, runId: event.runId });
  }
  if (rowSeq > 0) {
    if (minimaxPermission) {
      void notices.notifyPermissionRequest(key, "", spec.question || "");
    } else {
      void notices.notifyQuestion(key, spec.question || "");
    }
  }
}

/** Fold unflushed chunks before applying a live card update. Returning null
 * from the transform skips the card and keeps any drained rows live, so a
 * replay cannot drop buffered text or split the next delta into a new row. */
function updateLiveMessages(
  deps: EngineEventDeps,
  key: string,
  event: ChatEngineEvent,
  transform: (messages: Message[]) => Message[] | null,
  review?: PlanReview,
) {
  const pending = drainPending(key);
  deps.set((s) => {
    // A plan can arrive after done evicted the transcript. The card
    // alone cannot stand in for a fully loaded page on the next visit.
    const cur = s.bySession[key] ?? (event.kind === "plan_draft" || event.kind === "plan_review"
      ? { ...EMPTY_SESSION, historyEvicted: true }
      : EMPTY_SESSION);
    const base = applyPendingStream(cur, pending, s.models[event.engine]);
    const next = transform(settleLiveRows(base));
    if (!next && !pending) return s;
    return {
      bySession: { ...s.bySession, [key]: { ...cur, messages: next ?? base } },
      ...(next && review && {
        pendingPlanReviewsByKey: updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, [review], cur.planReviewResume),
      }),
    };
  });
}

const PLAN_STATUSES: readonly PlanReviewStatus[] = [
  "draft",
  "awaiting_review",
  "submitting",
  "approved",
  "changes_requested",
  "deferred",
  "cancelled",
  "expired",
  "superseded",
];

export function onPlanDraft(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const data = (event.data ?? {}) as {
    planId?: unknown;
    text?: unknown;
    replace?: unknown;
  };
  const planId = typeof data.planId === "string" ? data.planId.trim() : "";
  const text = typeof data.text === "string" ? data.text : "";
  if (!planId) return;
  updateLiveMessages(deps, key, event, (messages) =>
    applyPlanDraft(messages, {
      planId,
      text,
      replace: data.replace === true,
      engine: event.engine,
      sessionId: event.sessionId,
      runId: event.runId,
      ts: event.ts ?? Date.now(),
    }),
  );
}

export function onPlanReview(notices: EventNotifications, event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const record = event.data as PlanReview | null | undefined;
  // Fail closed on a malformed record: a card without identity/revision
  // could never be CAS-arbitrated, so it must not reach the timeline.
  if (
    !record ||
    typeof record.planId !== "string" ||
    !record.planId.trim() ||
    typeof record.revision !== "number" ||
    !PLAN_STATUSES.includes(record.status)
  ) {
    return;
  }
  const statusOf = () =>
    planRevisionStatus(deps.get().bySession[key]?.messages ?? [], record.planId, record.revision);
  const before = statusOf() ?? deps.get().pendingPlanReviewsByKey[key]?.find(
    (item) => item.planId === record.planId && item.revision === record.revision,
  )?.status;
  updateLiveMessages(deps, key, event, (messages) => applyPlanReview(messages, record), record);
  // Notify a revision once, when it first enters review (new, or upgraded
  // from its draft). A re-broadcast, a replay that moves a deferred or
  // submitting card back, or a stale frame the card rejected stays silent.
  const firstSight = before === undefined || before === "draft";
  if (firstSight && statusOf() === "awaiting_review") {
    void notices.notifyPlanReview(key, record.title);
  }
}

export function onPlanReviewSettled(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const data = (event.data ?? {}) as {
    planId?: unknown;
    revision?: unknown;
    status?: unknown;
  };
  const planId = typeof data.planId === "string" ? data.planId.trim() : "";
  const revision = typeof data.revision === "number" ? data.revision : -1;
  const status = data.status as PlanReviewStatus;
  if (!planId || revision < 0 || !PLAN_STATUSES.includes(status)) return;
  patchPlanReview(deps.set, key, planId, revision, (record) =>
    record.status === status ? record : { ...record, status }, true);
}

export function onQuestionSettled(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const data = event.data as { requestId?: string; decision?: "allow" | "deny"; status?: "answered" | "dismissed" } | null;
  const requestId = data?.requestId?.trim();
  if (!requestId) return;
  patchQuestionByRequestId(deps.set, key, event.runId, requestId, (question) => {
    if (question.status !== "pending") return question;
    if (question.permission) {
      const { toolName, scope } = question.permission;
      return {
        ...question,
        status: data?.decision === "allow" ? "answered" :
          data?.decision === "deny" ? "dismissed" : "cancelled",
        permission: scope ? { toolName, scope } : { toolName },
      };
    }
    if (event.engine === "omp" && (data?.status === "answered" || data?.status === "dismissed")) {
      return { ...question, status: data.status };
    }
    return data?.decision ? question : { ...question, status: "cancelled" };
  });
  // A settled frame ends its round: whatever the CLI was waiting on is gone.
  const loop = askLoops.get(key);
  if (loop?.runId === event.runId && loop.requestId === requestId) askLoops.delete(key);
}

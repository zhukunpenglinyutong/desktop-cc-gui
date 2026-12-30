import { invoke } from "../transport";
import type {
  PlanReview, PlanReviewDecision, PlanRespondOutcome,
} from "./conversation";

export const accessCommands = {
  // granted directories (desktop-only commands; the settings list hides on web)
  listGrantedRoots: () => invoke<string[]>("list_granted_roots"),
  /** Directory a grant for `path` would cover (path itself when a dir, else
   * its parent) — the grant card shows this before the user approves. */
  grantScope: (path: string) => invoke<string>("grant_scope", { path }),
  /** Persist a user-approved directory grant; subsequent claude launches
   * receive it as --add-dir. */
  grantRoot: (path: string) => invoke<void>("grant_root", { path }),
  /** Answer a pending AskUserQuestion card (claude control protocol).
   * `answers` maps each question's text to the chosen label(s); null = the
   * user skipped the question. Routed by run id (falls back to session id). */
  answerQuestion: (
    sessionId: string,
    requestId: string,
    answers: Record<string, string | string[]> | null,
  ) => invoke<void>("answer_question", { sessionId, requestId, answers }),
  /** 提交计划审批决策（approve / request_changes / defer）。重复提交同一
   *  revision 返回 conflict 与当前状态，不会重复执行。 */
  respondPlanReview: (
    planId: string,
    expectedRevision: number,
    decision: PlanReviewDecision,
    feedback?: string,
  ) =>
    invoke<PlanRespondOutcome>("respond_plan_review", {
      planId,
      expectedRevision,
      decision,
      feedback: feedback ?? null,
    }),
  /** 启动时恢复仍在等待用户处理的计划。 */
  listPendingPlanReviews: () => invoke<PlanReview[]>("list_pending_plan_reviews"),
  /** 会话的计划审批历史（重启后历史页加载；按 planId/revision 去重）。 */
  listPlanReviews: (engine: string, sessionId: string) =>
    invoke<PlanReview[]>("list_plan_reviews", { engine, sessionId }),
  revokeGrantedRoot: (path: string) => invoke<void>("revoke_granted_root", { path }),
};

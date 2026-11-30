import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useChatStore } from "../store";
import { centerColumnClass } from "../chat-column";
import { useScopedSessionKey } from "../split/session-scope";
import { QuestionCard } from "./QuestionCard";
import { memoizeMessageHistory } from "./memoize-message-history";

/**
 * The active session's pending AskUserQuestion, or null. The dock takes over
 * the composer while a question is pending, so both the footer (to hide the
 * composer) and the dock itself resolve it through this hook.
 */
function usePendingQuestionQueue() {
  const key = useScopedSessionKey();
  const pendingQuestion = useMemo(() => memoizeMessageHistory((messages) => {
    for (let i = messages.length - 1; i >= 0; i--) {
      const m = messages[i];
      if (m.role !== "question" || m.question?.status !== "pending") continue;
      let message = m;
      let count = m.question.permission ? 1 : 0;
      for (let j = i - 1; j >= 0; j--) {
        const candidate = messages[j];
        if (candidate.question?.permission && candidate.question.status === "pending" &&
          candidate.question.runId === m.question.runId) {
          message = candidate;
          count++;
        }
      }
      return { message, count };
    }
    return null;
  }), []);
  return useChatStore((s) => key ? pendingQuestion(s.bySession[key]?.messages) : null);
}

export function usePendingQuestion() {
  return usePendingQuestionQueue()?.message ?? null;
}

/**
 * Question panel that replaces the composer area while the CLI waits on the
 * control protocol: it covers the input box instead of pushing chat content
 * around, and the only exits are answering, the free-form input, or ignore.
 */
export function QuestionDock({ onStop }: { onStop?: () => void } = {}) {
  const pending = usePendingQuestionQueue();
  const { t } = useTranslation();
  const wide = useChatStore((s) => s.wideLayout);
  if (!pending) return null;
  return (
    <div className={centerColumnClass(wide)}>
      <div className="rounded-xl border border-border-secondary bg-background-secondary-default px-3.5 py-3 shadow-lg">
        {pending.count > 0 && (
          <div className="mb-2 text-caption-1-regular text-text-secondary" role="status">
            {t("chat.toolPermissionPending", { count: pending.count })}
          </div>
        )}
        <QuestionCard message={pending.message} />
        {pending.count > 0 && onStop && (
          <button type="button" onClick={onStop}
            className="mt-2 rounded-md px-2.5 py-1 text-caption-1-medium text-text-secondary hover:bg-background-tertiary-hover focus-visible:outline focus-visible:outline-2 focus-visible:outline-border-focus-ring active:opacity-80">
            {t("chat.stop")}
          </button>
        )}
      </div>
    </div>
  );
}

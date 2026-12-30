import { useEffect, useRef, useState } from "react";
import type { TFunction } from "i18next";
import type { Feedback } from "./components";

/** A persistent failure or a newer message supersedes any pending expiry. */
export function useSkillFeedback() {
  const [feedback, setFeedback] = useState<Feedback>(null);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);

  function flash(next: Feedback, ttlMs = 4000) {
    window.clearTimeout(timer.current);
    setFeedback(next);
    if (ttlMs > 0) {
      timer.current = window.setTimeout(() => {
        setFeedback((current) => (current === next ? null : current));
      }, ttlMs);
    }
  }

  return { feedback, flash };
}

export function skillErrorText(error: unknown, t: TFunction) {
  if (error && typeof error === "object" && "code" in error && error.code === "stale_install") {
    return t("skills.feedback.installChanged");
  }
  return error instanceof Error ? error.message : String(error);
}

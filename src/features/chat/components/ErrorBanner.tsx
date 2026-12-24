import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { cx } from "@/utils/cx";

const AUTO_DISMISS_MS = 10_000;

/** Keep full upstream errors scrollable without displacing the conversation. */
export function ErrorBanner({
  message,
  onDismiss,
  onRetry,
  className,
}: {
  message: string | null;
  onDismiss: () => void;
  onRetry?: () => void;
  className?: string;
}) {
  const { t } = useTranslation();
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const paused = hovered || focused;
  const remainingMs = useRef(AUTO_DISMISS_MS);
  const startedAt = useRef(0);
  const rootRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    remainingMs.current = AUTO_DISMISS_MS;
  }, [message]);

  useEffect(() => {
    if (!message || paused || onRetry) return;
    startedAt.current = Date.now();
    const timer = window.setTimeout(() => {
      remainingMs.current = 0;
      onDismiss();
    }, remainingMs.current);
    return () => {
      window.clearTimeout(timer);
      remainingMs.current = Math.max(
        0,
        remainingMs.current - (Date.now() - startedAt.current),
      );
    };
  }, [message, onDismiss, onRetry, paused]);

  if (!message) return null;
  return (
    <div
      ref={rootRef}
      role="alert"
      onPointerEnter={() => setHovered(true)}
      onPointerLeave={() => setHovered(false)}
      onFocus={() => setFocused(true)}
      onBlur={(event) => {
        if (!rootRef.current?.contains(event.relatedTarget as Node | null)) {
          setFocused(false);
        }
      }}
      className={cx(
        "flex min-w-0 shrink-0 items-start gap-2 rounded-lg border border-border-error-default bg-background-tertiary-error px-3 py-2 text-body-regular text-text-error-primary",
        className,
      )}
    >
      <span
        tabIndex={0}
        className="max-h-32 max-h-[min(8rem,12dvh)] min-w-0 flex-1 overflow-y-auto overscroll-contain whitespace-pre-wrap break-all [@media(max-height:500px)]:max-h-6"
      >
        {message}
      </span>
      {onRetry && (
        <button
          type="button"
          onClick={onRetry}
          className="shrink-0 cursor-pointer rounded px-1.5 py-0.5 text-caption-1-medium underline-offset-2 hover:bg-background-tertiary-hover hover:underline"
        >
          {t("common.retry")}
        </button>
      )}
      <button
        type="button"
        aria-label={t("common.close")}
        onClick={onDismiss}
        className="shrink-0 cursor-pointer rounded p-0.5 hover:bg-background-tertiary-hover"
      >
        ×
      </button>
    </div>
  );
}

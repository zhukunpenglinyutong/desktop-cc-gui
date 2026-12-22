import { useTranslation } from "react-i18next";
import Copy from "lucide-react/dist/esm/icons/copy";
import Check from "lucide-react/dist/esm/icons/check";
import { useCopied } from "@/hooks/use-copied";

/** Shared focus and disabled styles for timeline actions. */
export const ICON_BTN =
  "message-action-btn flex size-6 cursor-pointer items-center justify-center rounded-md text-foreground-icon-secondary transition-colors hover:bg-background-tertiary-hover hover:text-foreground-icon-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring focus-visible:outline-none aria-disabled:cursor-not-allowed aria-disabled:opacity-50 aria-disabled:hover:bg-transparent aria-disabled:hover:text-foreground-icon-secondary";

export const ICON_BTN_FROZEN =
  "disabled:cursor-not-allowed disabled:opacity-50 disabled:hover:bg-transparent disabled:hover:text-foreground-icon-secondary";

export function MessageCopyButton({
  text,
  className = "",
  disabled = false,
}: {
  text: string;
  className?: string;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();
  return (
    <button
      type="button"
      aria-label={copied ? t("chat.copied") : t("chat.copy")}
      title={copied ? t("chat.copied") : t("chat.copy")}
      disabled={disabled}
      onClick={() => copy(text)}
      className={`${ICON_BTN} ${ICON_BTN_FROZEN} message-copy-btn ${className}`}
    >
      {copied ? (
        <Check className="size-3.5 text-notification-success-foreground" aria-hidden />
      ) : (
        <Copy className="size-3.5" aria-hidden />
      )}
    </button>
  );
}

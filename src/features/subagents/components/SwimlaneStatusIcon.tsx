import Circle from "lucide-react/dist/esm/icons/circle";
import CircleAlert from "lucide-react/dist/esm/icons/circle-alert";
import CircleCheck from "lucide-react/dist/esm/icons/circle-check";
import LoaderCircle from "lucide-react/dist/esm/icons/loader-circle";
import Pause from "lucide-react/dist/esm/icons/pause";
import Square from "lucide-react/dist/esm/icons/square";

export type SwimlaneStatus = "active" | "paused" | "stopped" | "complete" | "pending" | "failed" | "blocked";

export function SwimlaneStatusIcon({ state }: { state: SwimlaneStatus }) {
  if (state === "active") {
    return <LoaderCircle className="size-3.5 shrink-0 text-button-ghost-foreground motion-safe:animate-spin" aria-hidden />;
  }
  if (state === "complete") {
    return <CircleCheck className="size-3.5 shrink-0 text-notification-success-foreground" aria-hidden />;
  }
  if (state === "paused") {
    return <Pause className="size-3.5 shrink-0 text-foreground-icon-tertiary" aria-hidden />;
  }
  if (state === "stopped") {
    return <Square className="size-2.5 shrink-0 text-foreground-icon-tertiary" aria-hidden />;
  }
  if (state === "failed" || state === "blocked") {
    return <CircleAlert className={state === "failed"
      ? "size-3.5 shrink-0 text-text-error-primary"
      : "size-3.5 shrink-0 text-text-warning-primary"} aria-hidden />;
  }
  return <Circle className="size-3.5 shrink-0 text-foreground-icon-tertiary" aria-hidden />;
}

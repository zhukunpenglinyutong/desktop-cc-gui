import { useTranslation } from "react-i18next";
import AudioLines from "lucide-react/dist/esm/icons/audio-lines";
import LoaderCircle from "lucide-react/dist/esm/icons/loader-circle";
import Square from "lucide-react/dist/esm/icons/square";
import { useChatStore } from "@/features/chat/store";
import { useLiveVoiceStore } from "./voice-store";

/**
 * The only live-voice entry point. It replaces the former always-on-top
 * window: one composer toolbar button starts/stops talking and reflects the
 * ASR connection state inline.
 */
export function LiveControlLauncher() {
  const { t } = useTranslation();
  const activeSession = useChatStore((state) => state.active);
  const phase = useLiveVoiceStore((state) => state.phase);
  const error = useLiveVoiceStore((state) => state.error);
  const toggle = useLiveVoiceStore((state) => state.toggle);

  const busy =
    phase === "connecting" || phase === "thinking" || phase === "acting";
  const disabled =
    busy ||
    (!activeSession &&
      (phase === "idle" ||
        phase === "stopped" ||
        phase === "error" ||
        phase === "ready"));
  const statusLabel =
    phase === "listening"
      ? t("liveControl.stopTalking")
      : phase === "ready"
        ? t("liveControl.startTalking")
        : phase === "connecting"
          ? t("liveControl.status.connecting")
          : phase === "thinking"
            ? t("liveControl.status.thinking")
            : phase === "acting"
              ? t("liveControl.status.acting")
              : t("liveControl.open");
  const label = error
    ? `${statusLabel}: ${error}`
    : !activeSession
      ? t("liveControl.noActiveSession")
      : phase === "ready" || phase === "idle"
        ? `${statusLabel} · ${t("liveControl.spaceHint")}`
        : statusLabel;

  const stateClass =
    phase === "listening"
      ? "bg-button-primary text-text-white hover:opacity-90"
      : phase === "error"
        ? "text-text-error-primary hover:bg-background-tertiary-error"
        : phase === "ready"
          ? "bg-background-secondary-default text-text-primary hover:bg-background-primary-hover"
          : "text-text-secondary hover:bg-background-secondary-hover hover:text-text-primary";

  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={() => void toggle()}
      className={`flex size-9 shrink-0 items-center justify-center rounded-full transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring disabled:cursor-wait disabled:opacity-50 ${stateClass}`}
    >
      {busy ? (
        <LoaderCircle className="size-4 animate-spin" aria-hidden />
      ) : phase === "listening" ? (
        <Square className="size-3.5 fill-current" aria-hidden />
      ) : (
        <AudioLines className="size-4.5" aria-hidden />
      )}
    </button>
  );
}

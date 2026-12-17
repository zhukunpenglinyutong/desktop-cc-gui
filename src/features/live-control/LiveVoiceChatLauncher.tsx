import { useTranslation } from "react-i18next";
import LoaderCircle from "lucide-react/dist/esm/icons/loader-circle";
import PhoneCall from "lucide-react/dist/esm/icons/phone-call";
import PhoneOff from "lucide-react/dist/esm/icons/phone-off";
import Volume2 from "lucide-react/dist/esm/icons/volume-2";
import { useChatStore } from "@/features/chat/store";
import { useVoiceChatStore } from "./voice-chat-store";

/**
 * Explicit full-duplex realtime-chat entry. Continuous listening can consume
 * model usage, so it always shows the cost hint and never starts implicitly.
 */
export function LiveVoiceChatLauncher() {
  const { t } = useTranslation();
  const activeSession = useChatStore((state) => state.active);
  const phase = useVoiceChatStore((state) => state.phase);
  const error = useVoiceChatStore((state) => state.error);
  const toggle = useVoiceChatStore((state) => state.toggle);

  const running =
    phase === "listening" ||
    phase === "agentWorking" ||
    phase === "narrating";
  const connecting = phase === "connecting";
  const disabled = connecting || (!activeSession && !running);
  const status =
    phase === "connecting"
      ? t("voiceChat.connecting")
      : phase === "listening"
        ? t("voiceChat.listening")
        : phase === "agentWorking"
          ? t("voiceChat.agentWorking")
          : phase === "narrating"
            ? t("voiceChat.narrating")
            : phase === "sleeping"
              ? t("voiceChat.sleeping")
              : t("voiceChat.open");
  const label = running ? `${status} · ${t("voiceChat.stop")}` : `${status} · ${t("voiceChat.hint")}`;
  const title = error ? `${label}: ${error}` : label;

  const stateClass =
    phase === "listening"
      ? "bg-button-primary text-text-white hover:opacity-90"
      : phase === "agentWorking"
        ? "bg-background-secondary-default text-text-primary hover:bg-background-primary-hover"
        : phase === "narrating"
          ? "bg-button-primary text-text-white hover:opacity-90"
          : phase === "error"
            ? "text-text-error-primary hover:bg-background-tertiary-error"
            : "text-text-secondary hover:bg-background-secondary-hover hover:text-text-primary";

  return (
    <button
      type="button"
      aria-label={title}
      title={title}
      disabled={disabled}
      onClick={() => void toggle()}
      className={`flex size-9 shrink-0 items-center justify-center rounded-full transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring disabled:cursor-wait disabled:opacity-50 ${stateClass}`}
    >
      {connecting ? (
        <LoaderCircle className="size-4 animate-spin" aria-hidden />
      ) : phase === "narrating" ? (
        <Volume2 className="size-4" aria-hidden />
      ) : running ? (
        <PhoneOff className="size-4" aria-hidden />
      ) : (
        <PhoneCall className="size-4" aria-hidden />
      )}
    </button>
  );
}

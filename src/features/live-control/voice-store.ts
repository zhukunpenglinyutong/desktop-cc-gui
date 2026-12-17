import { create } from "zustand";
import { sessionKey, useChatStore } from "@/features/chat/store";
import { FOCUS_COMPOSER_EVENT } from "@/features/chat/focus-composer";
import i18n from "@/lib/i18n";
import {
  LiveControlRealtimeSession,
  type LiveControlPhase,
} from "./realtime-session";

interface LiveVoiceState {
  phase: LiveControlPhase;
  talking: boolean;
  error: string;
  /** Start voice input from the composer button, including the first talk. */
  toggle: () => Promise<void>;
  /** Release a held Space key without cancelling a separate button click. */
  releaseSpace: () => Promise<void>;
  /** Stop and release the active microphone session. */
  stop: () => Promise<void>;
  clearError: () => void;
}

let runtime: LiveControlRealtimeSession | null = null;
let talkRequested = false;
let draftTarget: {
  key: string;
  base: string;
  separator: string;
} | null = null;

function captureDraftTarget(): void {
  const state = useChatStore.getState();
  const active = state.active;
  if (!active) {
    draftTarget = null;
    return;
  }
  const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
  const base = state.drafts[key] ?? "";
  draftTarget = {
    key,
    base,
    separator: base && !/\s$/.test(base) ? " " : "",
  };
}

function applyVoiceDraft(text: string): void {
  if (!draftTarget) return;
  useChatStore
    .getState()
    .setDraft(
      draftTarget.key,
      `${draftTarget.base}${draftTarget.separator}${text}`,
    );
}

function focusComposer(): void {
  window.dispatchEvent(new Event(FOCUS_COMPOSER_EVENT));
}

function clearCompletedDraftTarget(): void {
  if (!draftTarget) return;
  focusComposer();
  draftTarget = null;
}

/**
 * Main-window owner for live voice input. It replaces the former floating
 * control window: the composer toolbar button and the Space hold shortcut
 * drive the same Manual-mode Qwen ASR session.
 */
export const useLiveVoiceStore = create<LiveVoiceState>((set, get) => ({
  phase: "idle",
  talking: false,
  error: "",

  toggle: async () => {
    const current = get();
    if (current.phase === "connecting" || current.phase === "thinking" || current.phase === "acting") {
      return;
    }

    if (!runtime || current.phase === "stopped" || current.phase === "error" || current.phase === "idle") {
      if (!useChatStore.getState().active) {
        set({ phase: "error", error: i18n.t("liveControl.noActiveSession") });
        return;
      }
      set({ phase: "connecting", error: "", talking: false });
      captureDraftTarget();
      talkRequested = true;
      const session = new LiveControlRealtimeSession({
        onPhase: (phase) => {
          set((state) => ({
            phase,
            talking:
              phase === "paused" || phase === "stopped" || phase === "error"
                ? false
                : state.talking,
          }));
          if (phase === "paused" || phase === "stopped" || phase === "error") {
            talkRequested = false;
          }
        },
        onPartialTranscript: (text) => {
          set({ error: "" });
          applyVoiceDraft(text);
        },
        onFinalTranscript: (text) => {
          set({ error: "" });
          applyVoiceDraft(text);
          clearCompletedDraftTarget();
        },
        onError: (message) => {
          set((state) => ({
            talking: false,
            error: state.error && state.error.includes(message)
              ? state.error
              : state.error
                ? `${state.error} · ${message}`
                : message,
          }));
        },
      });
      runtime = session;
      try {
        await session.start();
      } catch {
        talkRequested = false;
        if (runtime === session) runtime = null;
        return;
      }
      if (runtime !== session) return;
      if (!talkRequested) return;
      set({ talking: true });
      try {
        await session.setTalkActive(true);
      } catch (error) {
        set({
          talking: false,
          error: error instanceof Error ? error.message : String(error),
        });
      }
      return;
    }

    if (current.phase === "ready") {
      if (!useChatStore.getState().active) {
        set({ phase: "error", error: i18n.t("liveControl.noActiveSession") });
        return;
      }
      captureDraftTarget();
      talkRequested = true;
      set({ talking: true });
      try {
        await runtime.setTalkActive(true);
      } catch (error) {
        set({
          talking: false,
          error: error instanceof Error ? error.message : String(error),
        });
      }
      return;
    }

    if (current.phase === "listening" || current.talking) {
      talkRequested = false;
      set({ talking: false });
      try {
        await runtime.setTalkActive(false);
      } catch (error) {
        set({ error: error instanceof Error ? error.message : String(error) });
      }
    }
  },

  releaseSpace: async () => {
    talkRequested = false;
    const state = get();
    if (state.phase === "listening" || state.talking) {
      await state.toggle();
    }
  },

  stop: async () => {
    talkRequested = false;
    const session = runtime;
    runtime = null;
    set({ talking: false });
    if (session) await session.stop().catch(() => {});
    set({ phase: "stopped" });
  },

  clearError: () => set({ error: "", phase: get().phase === "error" ? "idle" : get().phase }),
}));

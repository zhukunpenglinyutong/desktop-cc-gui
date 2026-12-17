import { create } from "zustand";
import { sessionKey, useChatStore } from "@/features/chat/store";
import type { ActiveSession } from "@/features/chat/store/persistence";
import type { Message } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import {
  VoiceChatSession,
  type VoiceChatSessionPhase,
} from "./voice-chat-session";
import { ContinuousVoiceInput } from "./voice-chat-input";

export type VoiceChatModePhase =
  | "idle"
  | "connecting"
  | "listening"
  | "agentWorking"
  | "narrating"
  | "sleeping"
  | "error";

interface VoiceChatState {
  phase: VoiceChatModePhase;
  error: string;
  toggle: () => Promise<void>;
  stop: () => Promise<void>;
}

const IDLE_TIMEOUT_MS = 60_000;
// Server VAD commits an item after a short silence. Keep a second, slightly
// longer settle window so several clauses from one speaking burst are sent as
// one CC GUI Turn instead of turning every sentence into a queue row.
const TRANSCRIPT_SETTLE_MS = 800;
const NARRATOR_ECHO_GRACE_MS = 2_500;
const RECENT_NARRATION_LIMIT = 5;

interface VoiceChatRuntime {
  narrator: VoiceChatSession;
  input: ContinuousVoiceInput;
}

let runtime: VoiceChatRuntime | null = null;
let unsubscribeChat: (() => void) | null = null;
let idleTimer: number | null = null;
let sessionPhase: VoiceChatSessionPhase = "listening";
let inputReady = false;
let pendingTranscriptParts: string[] = [];
let pendingTranscriptTarget: ActiveSession | null = null;
let transcriptCommitTimer: number | null = null;
let recentNarrations: string[] = [];
let lastNarrationEndedAt = 0;
let trackedKey: string | null = null;
let trackedStreaming = false;
let baselineSeq = 0;
let toolAnnounced = false;
const announcedInteractions = new Set<string>();

function maxSeq(messages: Message[]): number {
  return messages.reduce((max, message) => Math.max(max, message.seq), 0);
}

function compactSpeechText(text: string, limit = 600): string {
  const clean = text
    .replace(/```[\s\S]*?```/g, " ")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/!\[[^\]]*]\([^)]*\)/g, " ")
    .replace(/\[([^\]]+)]\([^)]*\)/g, "$1")
    .replace(/[*_~#>]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  const chars = Array.from(clean);
  return chars.length > limit ? `${chars.slice(0, limit).join("")}...` : clean;
}

function normalizeSpeechText(text: string): string {
  return text
    .toLocaleLowerCase()
    .replace(/[\s\p{P}\p{S}]+/gu, "");
}

function speechSimilarity(left: string, right: string): number {
  if (!left || !right) return 0;
  if (left === right) return 1;
  const shorter = left.length <= right.length ? left : right;
  const longer = left.length <= right.length ? right : left;
  if (shorter.length >= 8 && longer.includes(shorter)) return 1;
  if (shorter.length < 2) return 0;

  const pairs = (value: string): Map<string, number> => {
    const counts = new Map<string, number>();
    for (let i = 0; i < value.length - 1; i += 1) {
      const pair = value.slice(i, i + 2);
      counts.set(pair, (counts.get(pair) ?? 0) + 1);
    }
    return counts;
  };
  const leftPairs = pairs(left);
  const rightPairs = pairs(right);
  let overlap = 0;
  for (const [pair, count] of leftPairs) {
    overlap += Math.min(count, rightPairs.get(pair) ?? 0);
  }
  return (2 * overlap) / (left.length - 1 + right.length - 1);
}

function isLikelyNarratorEcho(transcript: string): boolean {
  const echoWindowOpen =
    sessionPhase === "narrating" ||
    (lastNarrationEndedAt > 0 &&
      Date.now() - lastNarrationEndedAt <= NARRATOR_ECHO_GRACE_MS);
  if (!echoWindowOpen) return false;
  const normalized = normalizeSpeechText(transcript);
  if (!normalized) return false;
  return recentNarrations.some(
    (narration) => speechSimilarity(normalized, narration) >= 0.72,
  );
}

function clearTranscriptCommitTimer(): void {
  if (transcriptCommitTimer !== null) {
    window.clearTimeout(transcriptCommitTimer);
    transcriptCommitTimer = null;
  }
}

function takePendingTranscript(): {
  text: string;
  target: ActiveSession | null;
} | null {
  clearTranscriptCommitTimer();
  if (pendingTranscriptParts.length === 0) {
    pendingTranscriptTarget = null;
    return null;
  }
  const text = pendingTranscriptParts
    .join(" ")
    .replace(/\s+([，。！？；：、,.!?;:])/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
  const target = pendingTranscriptTarget;
  pendingTranscriptParts = [];
  pendingTranscriptTarget = null;
  return text ? { text, target } : null;
}

function flushPendingTranscript(): void {
  const pending = takePendingTranscript();
  if (pending) void submitUserTranscript(pending.text, pending.target);
}

function rememberNarration(text: string): void {
  const normalized = normalizeSpeechText(text);
  if (!normalized) return;
  recentNarrations = [...recentNarrations, normalized].slice(
    -RECENT_NARRATION_LIMIT,
  );
}

function narrateText(text: string): void {
  if (!runtime) return;
  rememberNarration(text);
  runtime.narrator.enqueueNarration(text);
}

function interactionKey(message: Message, kind: string): string {
  return `${message.actionSeq ?? message.seq}:${message.role}:${kind}`;
}

function pendingInteractionMessage(messages: Message[]): {
  message: Message;
  kind: "question" | "permission" | "plan";
} | null {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const message = messages[i];
    if (message.seq <= baselineSeq) continue;
    if (message.role === "question" && message.question?.status === "pending") {
      return {
        message,
        kind: message.question.kind === "permission" ? "permission" : "question",
      };
    }
    if (message.role === "grant" && message.grant?.status === "pending") {
      return { message, kind: "permission" };
    }
    if (
      message.role === "plan_review" &&
      (message as Message & {
        planReview?: { status?: string };
      }).planReview?.status === "awaiting_review"
    ) {
      return { message, kind: "plan" };
    }
  }
  return null;
}

function finalAssistantText(messages: Message[]): string {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const message = messages[i];
    if (
      message.seq > baselineSeq &&
      message.role === "assistant" &&
      !message.live &&
      message.text.trim()
    ) {
      return compactSpeechText(message.text);
    }
  }
  return "";
}

function clearIdleTimer(): void {
  if (idleTimer !== null) {
    window.clearTimeout(idleTimer);
    idleTimer = null;
  }
}

function derivedPhase(): VoiceChatModePhase {
  if (!inputReady || sessionPhase === "connecting") return "connecting";
  if (sessionPhase === "narrating") return "narrating";
  return trackedStreaming ? "agentWorking" : "listening";
}

function refreshPhase(): void {
  if (!runtime) return;
  useVoiceChatStore.setState({ phase: derivedPhase() });
}

function scheduleIdle(): void {
  clearIdleTimer();
  if (!runtime || !inputReady || trackedStreaming || sessionPhase === "narrating") return;
  idleTimer = window.setTimeout(() => {
    void useVoiceChatStore.getState().stop().then(() => {
      if (!runtime) {
        useVoiceChatStore.setState({ phase: "sleeping", error: "" });
      }
    });
  }, IDLE_TIMEOUT_MS);
}

function narrate(key: string): void {
  narrateText(i18n.t(key));
  scheduleIdle();
}

function captureSession(state = useChatStore.getState()): void {
  const active = state.active;
  if (!active) {
    trackedKey = null;
    trackedStreaming = false;
    baselineSeq = 0;
    return;
  }
  trackedKey = sessionKey(active.engine, active.sessionId, active.workspacePath);
  trackedStreaming = state.streamingByKey[trackedKey] === true;
  baselineSeq = maxSeq(state.bySession[trackedKey]?.messages ?? []);
  toolAnnounced = false;
  announcedInteractions.clear();
}

function handleChatChange(
  state: ReturnType<typeof useChatStore.getState>,
  previous: ReturnType<typeof useChatStore.getState>,
): void {
  if (!runtime || !state.active) return;
  const active = state.active;
  const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
  if (key !== trackedKey) {
    flushPendingTranscript();
    captureSession(state);
    refreshPhase();
    scheduleIdle();
    return;
  }

  const messages = state.bySession[key]?.messages ?? [];
  const previousMessages = previous.bySession[key]?.messages ?? [];
  const nowStreaming = state.streamingByKey[key] === true;

  if (!trackedStreaming && nowStreaming) {
    baselineSeq = maxSeq(previousMessages);
    toolAnnounced = false;
    announcedInteractions.clear();
    trackedStreaming = true;
    clearIdleTimer();
    refreshPhase();
    narrate("voiceChat.progressStart");
    return;
  }

  if (trackedStreaming && !nowStreaming) {
    trackedStreaming = false;
    const final = finalAssistantText(messages);
    const error = state.bySession[key]?.error;
    if (final) {
      narrateText(final);
    } else if (error) {
      narrate("voiceChat.progressFailed");
    }
    refreshPhase();
    scheduleIdle();
    return;
  }

  if (!nowStreaming) return;
  clearIdleTimer();

  const interaction = pendingInteractionMessage(messages);
  if (interaction) {
    const keyId = interactionKey(interaction.message, interaction.kind);
    if (!announcedInteractions.has(keyId)) {
      announcedInteractions.add(keyId);
      narrate(
        interaction.kind === "permission"
          ? "voiceChat.progressPermission"
          : interaction.kind === "plan"
            ? "voiceChat.progressPlan"
            : "voiceChat.progressQuestion",
      );
    }
  }

  const hasNewTool = messages.some(
    (message) => message.seq > baselineSeq && message.role === "tool",
  );
  if (hasNewTool && !toolAnnounced) {
    toolAnnounced = true;
    narrate("voiceChat.progressWorking");
  }
}

async function submitUserTranscript(
  transcript: string,
  target?: ActiveSession | null,
): Promise<void> {
  const state = useChatStore.getState();
  const active = target ?? state.active;
  if (!active) {
    useVoiceChatStore.setState({
      phase: "error",
      error: i18n.t("liveControl.noActiveSession"),
    });
    return;
  }
  const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
  if (state.streamingByKey[key] === true) {
    // Spoken interjections are barge-ins, not background follow-ups. In
    // realtime chat a complete new utterance replaces the running Turn
    // immediately instead of parking every sentence in the queue card.
    await state.interrupt(active);
  }
  const latest = useChatStore.getState();
  await latest.send(transcript, [], undefined, active);
  scheduleIdle();
}

export const useVoiceChatStore = create<VoiceChatState>((set, get) => ({
  phase: "idle",
  error: "",

  toggle: async () => {
    const current = get();
    if (current.phase === "connecting") return;
    if (current.phase !== "idle" && current.phase !== "sleeping" && current.phase !== "error") {
      await current.stop();
      return;
    }

    const chat = useChatStore.getState();
    if (!chat.active) {
      set({ phase: "error", error: i18n.t("liveControl.noActiveSession") });
      return;
    }
    set({ phase: "connecting", error: "" });
    sessionPhase = "listening";
    inputReady = false;
    clearTranscriptCommitTimer();
    pendingTranscriptParts = [];
    pendingTranscriptTarget = null;
    recentNarrations = [];
    lastNarrationEndedAt = 0;
    captureSession(chat);

    const narrator = new VoiceChatSession({
      onPhase: (phase) => {
        const previousPhase = sessionPhase;
        sessionPhase = phase;
        if (phase === "listening" && previousPhase === "narrating") {
          lastNarrationEndedAt = Date.now();
        }
        if (phase === "narrating") {
          clearIdleTimer();
        } else if (phase === "listening" && inputReady) {
          scheduleIdle();
        }
        refreshPhase();
      },
      onError: (message) => {
        set((state) => ({
          error: state.error && state.error.includes(message)
            ? state.error
            : state.error
              ? `${state.error} · ${message}`
              : message,
        }));
      },
    });
    const input = new ContinuousVoiceInput({
      onSpeechStarted: () => {
        clearIdleTimer();
        clearTranscriptCommitTimer();
        narrator.interrupt();
        refreshPhase();
      },
      onSpeechStopped: () => {
        if (pendingTranscriptParts.length === 0) return;
        clearTranscriptCommitTimer();
        transcriptCommitTimer = window.setTimeout(() => {
          transcriptCommitTimer = null;
          flushPendingTranscript();
        }, TRANSCRIPT_SETTLE_MS);
      },
      onTranscript: (text) => {
        narrator.interrupt();
        if (isLikelyNarratorEcho(text)) {
          console.info("[live-control] ignored narrator echo from continuous ASR");
          return;
        }
        const clean = text.trim();
        if (!clean) return;
        if (pendingTranscriptParts.length === 0) {
          pendingTranscriptTarget = useChatStore.getState().active;
        }
        pendingTranscriptParts.push(clean);
        clearIdleTimer();
        clearTranscriptCommitTimer();
        transcriptCommitTimer = window.setTimeout(() => {
          transcriptCommitTimer = null;
          flushPendingTranscript();
        }, TRANSCRIPT_SETTLE_MS);
      },
      onError: (message) => {
        set((state) => ({
          error: state.error && state.error.includes(message)
            ? state.error
            : state.error
              ? `${state.error} · ${message}`
              : message,
        }));
      },
    });
    const nextRuntime = { narrator, input };
    runtime = nextRuntime;
    try {
      await Promise.all([input.start(), narrator.start()]);
    } catch {
      await Promise.allSettled([input.stop(), narrator.stop()]);
      if (runtime === nextRuntime) runtime = null;
      set({ phase: "error" });
      return;
    }
    if (runtime !== nextRuntime) return;

    inputReady = true;
    sessionPhase = "listening";
    unsubscribeChat = useChatStore.subscribe((state, previous) => {
      handleChatChange(state, previous);
    });
    trackedStreaming = trackedKey
      ? useChatStore.getState().streamingByKey[trackedKey] === true
      : false;
    refreshPhase();
    scheduleIdle();
  },

  stop: async () => {
    clearIdleTimer();
    unsubscribeChat?.();
    unsubscribeChat = null;
    const session = runtime;
    runtime = null;
    inputReady = false;
    sessionPhase = "listening";
    trackedKey = null;
    trackedStreaming = false;
    if (session) {
      await Promise.allSettled([session.input.stop(), session.narrator.stop()]);
    }
    flushPendingTranscript();
    recentNarrations = [];
    lastNarrationEndedAt = 0;
    set({ phase: "idle" });
  },
}));

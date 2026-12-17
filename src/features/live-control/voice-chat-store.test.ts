import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Message } from "@/lib/ipc";

const mocks = vi.hoisted(() => {
  const active = { engine: "codex", sessionId: "s-1", workspacePath: "/workspace" };
  const key = "codex/s-1";
  const listeners = new Set<
    (state: typeof chat, previous: typeof chat) => void
  >();
  const chat = {
    active,
    streamingByKey: {} as Record<string, true>,
    bySession: {} as Record<
      string,
      { streaming?: boolean; error?: string | null; messages: Message[] }
    >,
    send: vi.fn(async () => {}),
    queueMessage: vi.fn(),
    interrupt: vi.fn(async () => {}),
  };
  return {
    key,
    listeners,
    chat,
    narrators: [] as Array<{
      callbacks: {
        onPhase: (phase: "connecting" | "listening" | "narrating") => void;
        onError: (message: string) => void;
      };
      enqueueNarration: ReturnType<typeof vi.fn>;
      interrupt: ReturnType<typeof vi.fn>;
      stop: ReturnType<typeof vi.fn>;
    }>,
    inputs: [] as Array<{
      callbacks: {
        onSpeechStarted: () => void;
        onSpeechStopped: () => void;
        onTranscript: (text: string) => void;
        onError: (message: string) => void;
      };
      stop: ReturnType<typeof vi.fn>;
    }>,
  };
});

vi.mock("@/features/chat/store", () => ({
  sessionKey: () => mocks.key,
  useChatStore: {
    getState: () => mocks.chat,
    subscribe: (
      listener: (state: typeof mocks.chat, previous: typeof mocks.chat) => void,
    ) => {
      mocks.listeners.add(listener);
      return () => mocks.listeners.delete(listener);
    },
  },
}));

vi.mock("@/lib/i18n", () => ({
  default: { t: (key: string) => key },
}));

vi.mock("./voice-chat-session", () => ({
  VoiceChatSession: class {
    callbacks: (typeof mocks.narrators)[number]["callbacks"];
    enqueueNarration = vi.fn();
    interrupt = vi.fn();
    stop = vi.fn(async () => {});

    constructor(callbacks: (typeof mocks.narrators)[number]["callbacks"]) {
      this.callbacks = callbacks;
      mocks.narrators.push(this);
    }

    async start() {
      this.callbacks.onPhase("listening");
    }
  },
}));

vi.mock("./voice-chat-input", () => ({
  ContinuousVoiceInput: class {
    callbacks: (typeof mocks.inputs)[number]["callbacks"];
    stop = vi.fn(async () => {});

    constructor(callbacks: (typeof mocks.inputs)[number]["callbacks"]) {
      this.callbacks = callbacks;
      mocks.inputs.push(this);
    }

    async start() {}
  },
}));

const { useVoiceChatStore } = await import("./voice-chat-store");

function message(
  seq: number,
  role: string,
  text: string,
  extra: Partial<Message> = {},
): Message {
  return { seq, role, text, ts: null, ...extra };
}

function emitChat(patch: Partial<typeof mocks.chat>): void {
  const previous = mocks.chat;
  mocks.chat = { ...previous, ...patch };
  for (const listener of mocks.listeners) listener(mocks.chat, previous);
}

describe("realtime voice chat store", () => {
  beforeEach(async () => {
    vi.useRealTimers();
    await useVoiceChatStore.getState().stop();
    mocks.listeners.clear();
    mocks.narrators.length = 0;
    mocks.inputs.length = 0;
    mocks.chat.active = {
      engine: "codex",
      sessionId: "s-1",
      workspacePath: "/workspace",
    };
    mocks.chat.streamingByKey = {};
    mocks.chat.bySession = {};
    vi.clearAllMocks();
  });

  it("routes continuous ASR into the normal CC GUI Turn and narrates its milestones", async () => {
    vi.useFakeTimers();
    await useVoiceChatStore.getState().toggle();
    const narrator = mocks.narrators[0];
    const input = mocks.inputs[0];
    expect(useVoiceChatStore.getState().phase).toBe("listening");

    input.callbacks.onSpeechStarted();
    expect(narrator.interrupt).toHaveBeenCalled();

    input.callbacks.onTranscript("打开设置");
    input.callbacks.onSpeechStopped();
    await vi.advanceTimersByTimeAsync(800);
    expect(mocks.chat.send).toHaveBeenCalledWith(
      "打开设置",
      [],
      undefined,
      expect.objectContaining({ sessionId: "s-1" }),
    );

    emitChat({
      streamingByKey: { "codex/s-1": true },
      bySession: {
        "codex/s-1": {
          streaming: true,
          messages: [message(1, "user", "打开设置")],
        },
      },
    });
    expect(narrator.enqueueNarration).toHaveBeenCalledWith(
      "voiceChat.progressStart",
    );

    emitChat({
      bySession: {
        "codex/s-1": {
          streaming: true,
          messages: [
            message(1, "user", "打开设置"),
            message(2, "tool", "Read settings"),
          ],
        },
      },
    });
    expect(narrator.enqueueNarration).toHaveBeenCalledWith(
      "voiceChat.progressWorking",
    );

    emitChat({
      streamingByKey: {},
      bySession: {
        "codex/s-1": {
          streaming: false,
          messages: [
            message(1, "user", "打开设置"),
            message(2, "tool", "Read settings"),
            message(3, "assistant", "已经打开设置窗口。"),
          ],
        },
      },
    });
    expect(narrator.enqueueNarration).toHaveBeenLastCalledWith(
      "已经打开设置窗口。",
    );
  });

  it("merges short-pause ASR fragments into one Turn instead of creating queue rows", async () => {
    vi.useFakeTimers();
    await useVoiceChatStore.getState().toggle();
    const input = mocks.inputs[0];

    input.callbacks.onSpeechStarted();
    input.callbacks.onTranscript("明天威海天气怎么样");
    input.callbacks.onSpeechStopped();
    await vi.advanceTimersByTimeAsync(400);

    input.callbacks.onSpeechStarted();
    input.callbacks.onTranscript("需要穿厚外套吗");
    input.callbacks.onSpeechStopped();
    await vi.advanceTimersByTimeAsync(799);
    expect(mocks.chat.send).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(1);
    expect(mocks.chat.send).toHaveBeenCalledTimes(1);
    expect(mocks.chat.send).toHaveBeenCalledWith(
      "明天威海天气怎么样 需要穿厚外套吗",
      [],
      undefined,
      expect.objectContaining({ sessionId: "s-1" }),
    );
    expect(mocks.chat.queueMessage).not.toHaveBeenCalled();
  });

  it("interrupts the running CC GUI turn and sends a spoken interjection immediately", async () => {
    vi.useFakeTimers();
    mocks.chat.bySession = {
      "codex/s-1": {
        streaming: true,
        messages: [],
      },
    };
    mocks.chat.streamingByKey = {};
    await useVoiceChatStore.getState().toggle();
    mocks.chat.streamingByKey = { "codex/s-1": true };
    mocks.inputs[0].callbacks.onTranscript("今天北京天气怎么样");
    await vi.advanceTimersByTimeAsync(800);
    expect(mocks.chat.interrupt).toHaveBeenCalledWith(
      expect.objectContaining({ sessionId: "s-1" }),
    );
    expect(mocks.chat.send).toHaveBeenCalledTimes(1);
    expect(mocks.chat.interrupt.mock.invocationCallOrder[0]).toBeLessThan(
      mocks.chat.send.mock.invocationCallOrder[0],
    );
    expect(mocks.chat.queueMessage).not.toHaveBeenCalled();
  });

  it("drops transcripts that are only an echo of active narrator speech", async () => {
    vi.useFakeTimers();
    await useVoiceChatStore.getState().toggle();
    emitChat({
      streamingByKey: { "codex/s-1": true },
      bySession: {
        "codex/s-1": { streaming: true, messages: [] },
      },
    });
    mocks.narrators[0].callbacks.onPhase("narrating");
    mocks.inputs[0].callbacks.onTranscript("voiceChat.progressStart");
    mocks.inputs[0].callbacks.onSpeechStopped();
    await vi.advanceTimersByTimeAsync(800);
    expect(mocks.chat.send).not.toHaveBeenCalled();
    expect(mocks.chat.queueMessage).not.toHaveBeenCalled();
  });

  it("narrates pending confirmations without reading raw tool output", async () => {
    await useVoiceChatStore.getState().toggle();
    const narrator = mocks.narrators[0];
    emitChat({
      streamingByKey: { "codex/s-1": true },
      bySession: {
        "codex/s-1": {
          streaming: true,
          messages: [message(1, "user", "安装依赖")],
        },
      },
    });
    emitChat({
      bySession: {
        "codex/s-1": {
          streaming: true,
          messages: [
            message(1, "user", "安装依赖"),
            message(2, "question", "Choose install target", {
              question: {
                requestId: "q1",
                runId: "r1",
                questions: [],
                status: "pending",
              },
            }),
          ],
        },
      },
    });
    expect(narrator.enqueueNarration).toHaveBeenCalledWith(
      "voiceChat.progressQuestion",
    );
  });

  it("sleeps and closes both the ASR input and narrator after 60 seconds", async () => {
    vi.useFakeTimers();
    await useVoiceChatStore.getState().toggle();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(mocks.inputs[0].stop).toHaveBeenCalled();
    expect(mocks.narrators[0].stop).toHaveBeenCalled();
    expect(useVoiceChatStore.getState().phase).toBe("sleeping");
  });
});

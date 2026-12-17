import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => {
  const active = { engine: "codex", sessionId: "s-1", workspacePath: "/workspace" };
  const chat = {
    active,
    drafts: {} as Record<string, string>,
    bySession: {} as Record<string, { streaming?: boolean }>,
    send: vi.fn(async () => {}),
    queueMessage: vi.fn(),
    interrupt: vi.fn(async () => {}),
    setDraft: vi.fn((key: string, text: string) => {
      chat.drafts[key] = text;
    }),
  };
  return {
    active,
    chat,
    instances: [] as Array<{
      callbacks: {
        onPhase: (phase: string) => void;
        onPartialTranscript: (text: string) => void;
        onFinalTranscript: (text: string) => void;
      };
    }>,
    talkCalls: [] as boolean[],
    startResolvers: [] as Array<() => void>,
    deferStart: false,
  };
});

vi.mock("@/features/chat/store", () => ({
  sessionKey: (engine: string, sessionId: string | null) =>
    `${engine}/${sessionId ?? "new"}`,
  useChatStore: {
    getState: () => mocks.chat,
  },
}));

vi.mock("@/lib/i18n", () => ({
  default: { t: (key: string) => key },
}));

vi.mock("./realtime-session", () => ({
  LiveControlRealtimeSession: class {
    callbacks: (typeof mocks.instances)[number]["callbacks"];

    constructor(callbacks: {
      onPhase: (phase: string) => void;
      onPartialTranscript: (text: string) => void;
      onFinalTranscript: (text: string) => void;
    }) {
      this.callbacks = callbacks;
      mocks.instances.push(this);
    }

    async start() {
      const finish = () => {
        this.callbacks.onPhase("ready");
      };
      if (!mocks.deferStart) {
        finish();
        return;
      }
      await new Promise<void>((resolve) => {
        mocks.startResolvers.push(() => {
          finish();
          resolve();
        });
      });
    }

    async setTalkActive(active: boolean) {
      mocks.talkCalls.push(active);
      this.callbacks.onPhase(active ? "listening" : "thinking");
    }

    async stop() {
      this.callbacks.onPhase("stopped");
    }
  },
}));

const { useLiveVoiceStore } = await import("./voice-store");

describe("inline live voice store", () => {
  beforeEach(async () => {
    await useLiveVoiceStore.getState().stop();
    useLiveVoiceStore.setState({ phase: "idle", talking: false, error: "" });
    mocks.instances.length = 0;
    mocks.talkCalls.length = 0;
    mocks.startResolvers.length = 0;
    mocks.deferStart = false;
    mocks.chat.active = mocks.active;
    mocks.chat.drafts = {};
    mocks.chat.bySession = {};
    vi.clearAllMocks();
  });

  it("starts the ASR session and begins talking with the same click", async () => {
    await useLiveVoiceStore.getState().toggle();
    expect(mocks.instances).toHaveLength(1);
    expect(mocks.talkCalls).toEqual([true]);
    expect(useLiveVoiceStore.getState()).toMatchObject({
      phase: "listening",
      talking: true,
    });
  });

  it("cancels automatic talking when Space is released before connect completes", async () => {
    mocks.deferStart = true;
    const pending = useLiveVoiceStore.getState().toggle();
    expect(useLiveVoiceStore.getState().phase).toBe("connecting");
    await useLiveVoiceStore.getState().releaseSpace();
    mocks.startResolvers[0]();
    await pending;
    expect(mocks.talkCalls).toEqual([]);
    expect(useLiveVoiceStore.getState()).toMatchObject({
      phase: "ready",
      talking: false,
    });
  });

  it("streams partial text into the editable draft and replaces it with the final transcript", async () => {
    mocks.chat.drafts["codex/s-1"] = "已有草稿";
    await useLiveVoiceStore.getState().toggle();
    mocks.chat.setDraft.mockClear();

    mocks.instances[0].callbacks.onPartialTranscript("打开设置");
    expect(mocks.chat.setDraft).toHaveBeenLastCalledWith(
      "codex/s-1",
      "已有草稿 打开设置",
    );

    mocks.instances[0].callbacks.onFinalTranscript("打开设置窗口");
    expect(mocks.chat.setDraft).toHaveBeenLastCalledWith(
      "codex/s-1",
      "已有草稿 打开设置窗口",
    );
    expect(mocks.chat.send).not.toHaveBeenCalled();
    expect(mocks.chat.queueMessage).not.toHaveBeenCalled();
  });
});

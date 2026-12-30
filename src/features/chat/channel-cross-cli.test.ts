import { beforeEach, describe, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import {
  ENGINE_IDS,
  isChatModelId,
  normalizeModelIds,
  providerEntries,
  providerModel,
  providerModelConnection,
  PSEUDO_LOCAL,
  type EngineId,
} from "@/features/settings/providers";
import { ipc } from "@/lib/ipc";
import { NO_ATTACHMENT_MOVES } from "./store/attachments";
import { sessionKey, type ActiveSession } from "./store/persistence";
import {
  sessionLaunchModel,
  sessionModelInput,
  sessionProvider,
  usesEngineDefaultProvider,
  type SelectionState,
} from "./store/selection";
import { EMPTY_SESSION, type SessionState } from "./store/stream";
import { createTabActions } from "./store/tabs";
import type { ChatStore } from "./store/types";

const LOCAL_WS = "D:\\work\\demo";
const REMOTE_WS = "/wsl/demo";

const ENV_CONVENTION_ENGINES: Partial<
  Record<EngineId, { baseUrl: string; apiKey: string; model: string }>
> = {
  claude: {
    baseUrl: "ANTHROPIC_BASE_URL",
    apiKey: "ANTHROPIC_AUTH_TOKEN",
    model: "ANTHROPIC_MODEL",
  },
  kimi: {
    baseUrl: "KIMI_BASE_URL",
    apiKey: "KIMI_API_KEY",
    model: "KIMI_MODEL_NAME",
  },
  grok: {
    baseUrl: "GROK_BASE_URL",
    apiKey: "GROK_API_KEY",
    model: "GROK_MODEL",
  },
  codebuddy: {
    baseUrl: "CODEBUDDY_BASE_URL",
    apiKey: "CODEBUDDY_API_KEY",
    model: "CODEBUDDY_MODEL",
  },
};

describe("13-engine cross-CLI channel & model isolation matrix", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("covers all 13 ENGINE_IDS for providerModel and providerModelConnection precedence", () => {
    expect(ENGINE_IDS).toHaveLength(13);

    for (const engine of ENGINE_IDS) {
      const envKeys = ENV_CONVENTION_ENGINES[engine];
      if (envKeys) {
        const raw = {
          name: `${engine}-relay`,
          baseUrl: `https://flat-${engine}.example.invalid/v1`,
          apiKey: "mock-flat-token",
          model: `${engine}-flat-model`,
          env: {
            [envKeys.baseUrl]: `https://env-${engine}.example.invalid/v1`,
            [envKeys.apiKey]: "mock-env-token",
            [envKeys.model]: `${engine}-env-model`,
          },
          settingsConfig: {
            env: {
              [envKeys.baseUrl]: `https://nested-${engine}.example.invalid/v1`,
              [envKeys.apiKey]: "mock-nested-token",
              [envKeys.model]: `${engine}-nested-model`,
            },
          },
        };
        const [entry] = providerEntries(engine, { current: null, providers: { ch: raw } });
        expect(providerModel(engine, raw), `${engine} model env-over-flat`).toBe(
          `${engine}-nested-model`,
        );
        expect(providerModelConnection(engine, entry), `${engine} conn env-over-flat`).toEqual({
          baseUrl: `https://nested-${engine}.example.invalid/v1`,
          apiKey: "mock-nested-token",
        });

        // Flat env wins over flat fields when settingsConfig.env is absent.
        const flatEnvRaw = {
          ...raw,
          settingsConfig: undefined,
        };
        const [flatEnvEntry] = providerEntries(engine, {
          current: null,
          providers: { ch: flatEnvRaw },
        });
        expect(providerModel(engine, flatEnvRaw), `${engine} flat env model`).toBe(
          `${engine}-env-model`,
        );
        expect(providerModelConnection(engine, flatEnvEntry), `${engine} flat env conn`).toEqual({
          baseUrl: `https://env-${engine}.example.invalid/v1`,
          apiKey: "mock-env-token",
        });
      } else if (engine === "codex") {
        const raw = {
          name: "codex-relay",
          baseUrl: "https://flat-codex.example.invalid/v1",
          apiKey: "mock-flat-token",
          model: "codex-flat-model",
          settingsConfig: {
            config: [
              'model = "codex-toml-model"',
              'model_provider = "relay"',
              "",
              "[model_providers.relay]",
              'base_url = "https://toml-codex.example.invalid/v1"',
            ].join("\n"),
            auth: { OPENAI_API_KEY: "mock-auth-token" },
          },
        };
        const [entry] = providerEntries(engine, { current: null, providers: { ch: raw } });
        expect(providerModel(engine, raw)).toBe("codex-toml-model");
        expect(providerModelConnection(engine, entry)).toEqual({
          baseUrl: "https://toml-codex.example.invalid/v1",
          apiKey: "mock-auth-token",
        });
      } else {
        const raw = {
          name: `${engine}-relay`,
          baseUrl: `https://flat-${engine}.example.invalid/v1`,
          apiKey: "mock-flat-token",
          model: `${engine}-flat-model`,
        };
        const [entry] = providerEntries(engine, { current: null, providers: { ch: raw } });
        expect(providerModel(engine, raw), `${engine} flat model`).toBe(`${engine}-flat-model`);
        expect(providerModelConnection(engine, entry), `${engine} flat conn`).toEqual({
          baseUrl: `https://flat-${engine}.example.invalid/v1`,
          apiKey: "mock-flat-token",
        });
      }
    }

    // Claude-specific fallbacks: settingsConfig.model and ANTHROPIC_API_KEY.
    const claudeFallback = {
      name: "claude-fallback",
      baseUrl: "https://claude-fb.example.invalid",
      settingsConfig: {
        model: "claude-settings-model",
        env: { ANTHROPIC_API_KEY: "mock-api-key-placeholder" },
      },
    };
    const [claudeEntry] = providerEntries("claude", {
      current: null,
      providers: { fb: claudeFallback },
    });
    expect(providerModel("claude", claudeFallback)).toBe("claude-settings-model");
    expect(providerModelConnection("claude", claudeEntry)).toEqual({
      baseUrl: "https://claude-fb.example.invalid",
      apiKey: "mock-api-key-placeholder",
    });
  });

  it("normalizes engine-specific chat model spellings and filters non-chat models", () => {
    const validModels = [
      "claude-opus-4-6[1m]",
      "anthropic/claude-opus-4:high",
      "openrouter/google/gemini-2.5-pro",
      "custom:vendor/glm-5.3",
      "deepseek/deepseek-reasoner",
      "MiniMax-M2.5-highspeed",
      "auto",
      "gpt-5.4",
      "kimi-k2",
      "grok-4",
      "gemini-3.8-flash",
    ];
    const nonChatModels = [
      "text-embedding-3-large",
      "bge-m3",
      "whisper-1",
      "tts-1",
      "dall-e-3",
      "flux-pro",
      "sora-2",
      "rerank-v3",
    ];

    for (const id of validModels) {
      expect(isChatModelId(id), `expected chat model: ${id}`).toBe(true);
    }
    for (const id of nonChatModels) {
      expect(isChatModelId(id), `expected non-chat model filtered: ${id}`).toBe(false);
    }
    expect(
      normalizeModelIds([
        ...validModels,
        "  claude-opus-4-6[1m]  ",
        ...nonChatModels,
        "",
        "   ",
        42,
      ]),
    ).toEqual(validModels);
  });

  it("isolates default channels, session bindings, and remote workspaces across all 13 engines", () => {
    const providers = Object.fromEntries(ENGINE_IDS.map((engine) => [engine, `${engine}-default`]));
    const models = Object.fromEntries(ENGINE_IDS.map((engine) => [engine, `${engine}-default-model`]));
    const workspaceModels: Record<string, Record<string, string>> = {
      [REMOTE_WS]: Object.fromEntries(ENGINE_IDS.map((engine) => [engine, `${engine}-wsl-model`])),
    };

    for (const engine of ENGINE_IDS) {
      const boundTab: ActiveSession = {
        engine,
        sessionId: `${engine}-bound`,
        workspacePath: LOCAL_WS,
      };
      const remotePending: ActiveSession = {
        engine,
        sessionId: null,
        workspacePath: REMOTE_WS,
      };
      const localPending: ActiveSession = {
        engine,
        sessionId: null,
        workspacePath: LOCAL_WS,
      };
      const state: SelectionState = {
        active: boundTab,
        openTabs: [boundTab, remotePending, localPending],
        bySession: {
          [sessionKey(engine, boundTab.sessionId, LOCAL_WS)]: {
            activeProvider: `${engine}-session`,
            requestedModel: `${engine}-session-model`,
            messages: [],
          },
        },
        providers,
        models,
        workspaceModels,
        workspaces: [
          { path: LOCAL_WS, meta: null },
          { path: REMOTE_WS, meta: { wsl: { distro: "Ubuntu" } } },
        ],
        sessions: [
          {
            engine,
            sessionId: boundTab.sessionId!,
            workspacePath: LOCAL_WS,
            provider: `${engine}-session`,
            model: `${engine}-session-model`,
          },
        ],
      };

      // Session binding wins over desktop default and does not bleed into other engines.
      expect(sessionProvider(state, boundTab), `${engine} bound provider`).toBe(`${engine}-session`);
      expect(sessionModelInput(state, boundTab), `${engine} bound model`).toBe(`${engine}-session-model`);
      expect(usesEngineDefaultProvider(state, engine, `${engine}-session`)).toBe(false);
      expect(usesEngineDefaultProvider(state, engine, `${engine}-default`)).toBe(true);
      expect(usesEngineDefaultProvider({ providers: { [engine]: "" } }, engine, PSEUDO_LOCAL)).toBe(true);

      // Local pending tab inherits only its own engine's desktop default.
      expect(sessionProvider(state, localPending), `${engine} local pending provider`).toBe(
        `${engine}-default`,
      );
      expect(sessionLaunchModel(state, localPending), `${engine} local pending model`).toBe(
        `${engine}-default-model`,
      );

      // Remote/WSL pending tab never inherits desktop provider or desktop default model.
      expect(sessionProvider(state, remotePending), `${engine} remote pending provider`).toBeUndefined();
      expect(sessionLaunchModel(state, remotePending), `${engine} remote pending model`).toBe(
        `${engine}-wsl-model`,
      );

      // Unrelated engines still see their own default channels untouched.
      for (const other of ENGINE_IDS) {
        if (other === engine) continue;
        const otherPending: ActiveSession = {
          engine: other,
          sessionId: null,
          workspacePath: LOCAL_WS,
        };
        expect(sessionProvider(state, otherPending)).toBe(`${other}-default`);
        expect(sessionLaunchModel(state, otherPending)).toBe(`${other}-default-model`);
      }
    }
  });

  it("clears channel/model/pick/choice state when retargeting a pending tab across engines", () => {
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined);
    const sourceEngine = ENGINE_IDS[0];
    const sourceTab: ActiveSession = {
      engine: sourceEngine,
      sessionId: null,
      workspacePath: LOCAL_WS,
      provider: `${sourceEngine}-ch`,
      model: `${sourceEngine}-m`,
      launchId: "launch-old",
    };
    const oldKey = sessionKey(sourceEngine, null, LOCAL_WS);
    const seededSession: SessionState = {
      ...EMPTY_SESSION,
      activeProvider: `${sourceEngine}-ch`,
      activeModel: `${sourceEngine}-m`,
      requestedModel: `${sourceEngine}-m`,
      reportedModel: `${sourceEngine}-reported`,
      localModelPick: {
        provider: `${sourceEngine}-ch`,
        model: `${sourceEngine}-pick`,
        baseModel: null,
        baseStamp: null,
      },
      providerChoice: { requested: 5, committed: 5 },
      pendingRunId: "launch-old",
    };
    const store = createStore<ChatStore>(() => ({
      openTabs: [sourceTab],
      active: sourceTab,
      activeEngine: sourceEngine,
      workspaces: [],
      sessions: [],
      hiddenRemoteSessions: [],
      engines: [],
      bySession: { [oldKey]: seededSession },
      pendingPlanReviewsByKey: {},
      streamingByKey: {},
      retryingByKey: {},
      drafts: { [oldKey]: "keep draft" },
      composerAttachments: {},
      composerAttachmentMoves: NO_ATTACHMENT_MOVES,
      unseen: {},
      providers: {},
      models: {},
      efforts: {},
      workspaceDefaultEngines: {},
      sessionContributions: {},
      selectSession: vi.fn(async () => {}),
      setAppSettings: vi.fn(),
    }) as unknown as ChatStore);
    const actions = createTabActions({ set: store.setState, get: store.getState });
    store.setState(actions);

    let currentEngine: EngineId = sourceEngine;
    for (const targetEngine of ENGINE_IDS.slice(1)) {
      const prevKey = sessionKey(currentEngine, null, LOCAL_WS);
      const nextKey = sessionKey(targetEngine, null, LOCAL_WS);
      actions.setActiveEngine(targetEngine);

      const state = store.getState();
      expect(state.active?.engine).toBe(targetEngine);
      expect(state.active?.provider).toBeUndefined();
      expect(state.active?.model).toBeUndefined();
      expect(state.active?.launchId).toBeUndefined();
      expect(state.bySession[prevKey]).toBeUndefined();
      expect(state.bySession[nextKey]).toMatchObject({
        activeProvider: undefined,
        activeModel: undefined,
        requestedModel: undefined,
        reportedModel: undefined,
        localModelPick: undefined,
        providerChoice: undefined,
        pendingRunId: undefined,
      });
      expect(state.drafts[nextKey]).toBe("keep draft");
      currentEngine = targetEngine;
    }
  });
});

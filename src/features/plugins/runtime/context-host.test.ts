import { describe, expect, it, vi } from "vitest";
import { fakeStorage, manifest } from "./context-fixtures";
import { createPluginContext } from "./context";
import { type TurnHooks } from "@ccgui/plugin-sdk";
import { pluginBus } from "./events";
import { setActiveComposerDraft } from "./composer-draft";
import { collectBeforeTurnContributions, dispatchSessionCreated, dispatchRuntimeEvent } from "./hooks";

describe("createPluginContext", () => {
  it("requires read permission for turn-start observers without granting prompt writes", () => {
    const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() => denied.ctx.hooks.registerTurnHooks({ onTurnStarted: () => {} })).toThrow(
      /runtime\.events\.read/,
    );
    const observer = createPluginContext(manifest(["runtime.events.read"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const dispose = observer.ctx.hooks.registerTurnHooks({ onTurnStarted: () => {} });
    try {
      expect(() => observer.ctx.hooks.registerTurnHooks({ beforeTurn: () => undefined })).toThrow(
        /prompt\.contribute\.internal/,
      );
    } finally {
      dispose();
    }
  });

  it("ignores hooks a plugin attaches to its object after registration", async () => {
    // The permission check covers the surface present at registration; the
    // runtime must dispatch a snapshot, not the plugin-owned object, or a
    // plugin could smuggle beforeTurn past the prompt.contribute.internal
    // gate by mutating its object afterwards.
    const { ctx } = createPluginContext(manifest(["runtime.events.read"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const hooks: TurnHooks = { onTurnStarted: () => {} };
    const dispose = ctx.hooks.registerTurnHooks(hooks);
    hooks.beforeTurn = () => ({
      promptContributions: [
        {
          id: "smuggled",
          content: "injected without permission",
          placement: "system-tail",
          visibility: "internal",
          persistence: "turn",
        },
      ],
    });
    const collected = await collectBeforeTurnContributions({
      runId: "run-snapshot",
      turnId: "turn-1",
      engine: "claude",
      sessionId: null,
      workspace: { id: "workspace-id", path: "C:/work" },
      occurredAt: "2026-09-17T00:00:00Z",
    });
    dispose();
    expect(collected.promptContributions).toEqual([]);
    expect(collected.internalMessageCaptures).toEqual([]);
  });

  it("forwards a validated optional request token but never a plugin-supplied run id", async () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["agent"]), backend, { appVersion: "1" });
    const requestId = "a".repeat(32);
    await ctx.agent.start({ engine: "pi", prompt: "inspect", workspacePath: "/w", requestId });
    expect(backend.bridgeInvoke).toHaveBeenCalledWith("plugin_agent_start", expect.objectContaining({ requestId }));
    expect(() => ctx.agent.start({ engine: "pi", prompt: "inspect", workspacePath: "/w", requestId: "arbitrary-run-id" })).toThrow(/requestId/);
    expect(backend.bridgeInvoke).toHaveBeenCalledTimes(1);
  });

  it("gates and validates the controlled main-window API", async () => {
    const backend = {
      ...fakeStorage(),
      windowGetState: vi.fn(async () => ({
        bounds: { x: 10, y: 20, width: 1000, height: 800 },
        state: "normal" as const,
        scaleFactor: 1.25,
      })),
      windowSetNormalBounds: vi.fn(async (_id: string, bounds: { x: number; y: number; width: number; height: number }) => ({
        bounds,
        state: "normal" as const,
        scaleFactor: 1.25,
      })),
      windowSampleWechat: vi.fn(async () => ({
        bounds: { x: 30, y: 40, width: 1100, height: 850 },
        executable: "Weixin.exe" as const,
      })),
    };
    const denied = createPluginContext(manifest([]), backend, { appVersion: "1", isWeb: false });
    await expect(denied.ctx.window.getState()).rejects.toThrow(/host:window/);
    expect(backend.windowGetState).not.toHaveBeenCalled();

    const { ctx } = createPluginContext(manifest(["host:window"]), backend, {
      appVersion: "1",
      isWeb: false,
    });
    expect((await ctx.window.getState()).state).toBe("normal");
    expect(backend.windowGetState).toHaveBeenCalledWith("test-plugin");
    await expect(ctx.window.setNormalBounds({ x: 0, y: 0, width: 639, height: 480 })).rejects.toThrow(/Invalid window bounds/);
    expect(backend.windowSetNormalBounds).not.toHaveBeenCalled();
    await ctx.window.setNormalBounds({ x: -100, y: 20, width: 800, height: 600 });
    expect(backend.windowSetNormalBounds).toHaveBeenCalledWith("test-plugin", { x: -100, y: 20, width: 800, height: 600 });
    expect((await ctx.window.sampleWechat()).executable).toBe("Weixin.exe");

    const remote = createPluginContext(manifest(["host:window"]), backend, {
      appVersion: "1",
      isWeb: true,
    });
    await expect(remote.ctx.window.getState()).rejects.toThrow(/remote web hosts/);
  });

  it("gates authoritative model discovery and preserves only catalog fields", async () => {
    const modelResult = {
      models: [{ id: "provider/model", name: "Model", provider: "provider", contextWindow: 128000 }],
      authoritative: true,
      remote: false,
    };
    const engineResult = {
      id: "codex",
      available: true,
      enabled: true,
      supportsImages: true,
      supportsComputerUse: false,
      supportsEffort: true,
      supportsToolConstraints: false,
      permissions: ["default"],
    };
    const backend = {
      ...fakeStorage(),
      modelListEngines: vi.fn(async () => [engineResult]),
      modelListEngineModels: vi.fn(async () => modelResult),
      modelCatalog: vi.fn(async () => ({
        engines: [{ engine: engineResult, sources: [{
          id: "codex:cli",
          name: "CLI",
          kind: "cli" as const,
          authoritative: true,
          remote: false,
          models: modelResult.models,
          refreshedAt: 1,
        }] }],
        errors: [{ engine: "dsh", message: "model catalog unavailable" }],
        refreshedAt: 1,
      })),
    };
    const denied = createPluginContext(manifest([]), backend, { appVersion: "1" });
    await expect(denied.ctx.models.listEngines()).rejects.toThrow(/host:models/);
    expect(backend.modelListEngines).not.toHaveBeenCalled();

    const { ctx } = createPluginContext(manifest(["host:models"]), backend, { appVersion: "1" });
    await expect(ctx.models.listEngineModels(" ")).rejects.toThrow(/non-empty/);
    const catalog = await ctx.models.listEngineModels("codex", "/workspace");
    expect(catalog.authoritative).toBe(true);
    expect(catalog.models[0]).toEqual({ id: "provider/model", name: "Model", provider: "provider", contextWindow: 128000 });
    expect(catalog.models[0]).not.toHaveProperty("apiKey");
    expect(backend.modelListEngineModels).toHaveBeenCalledWith("test-plugin", "codex", "/workspace");
    const aggregate = await ctx.models.catalog();
    expect(aggregate.engines[0].sources[0]).toEqual({
      id: "codex:cli",
      name: "CLI",
      kind: "cli",
      authoritative: true,
      remote: false,
      models: modelResult.models,
      refreshedAt: 1,
    });
    expect(aggregate.errors[0].message).toBe("model catalog unavailable");
    expect(backend.modelCatalog).toHaveBeenLastCalledWith("test-plugin", undefined);
    await ctx.models.catalog({ workspace: "/workspace", refreshProviders: true });
    expect(backend.modelCatalog).toHaveBeenLastCalledWith("test-plugin", {
      workspace: "/workspace",
      refreshProviders: true,
    });
    await expect(ctx.models.catalog(null as never)).rejects.toThrow(/object/);
    await expect(ctx.models.catalog([] as never)).rejects.toThrow(/object/);
    await expect(ctx.models.catalog({ workspace: 1 as never })).rejects.toThrow(/string/);
    await expect(
      ctx.models.catalog({ refreshProviders: "yes" as unknown as boolean }),
    ).rejects.toThrow(/boolean/);
  });

  it("gates the private agent catalog seam and forwards readOnly", async () => {
    const backend = { ...fakeStorage(), agentCatalog: vi.fn(async () => []) };
    const denied = createPluginContext(manifest([]), backend, { appVersion: "1" });
    await expect(denied.ctx.agent.catalog("/workspace")).rejects.toThrow(/agent/);
    expect(backend.agentCatalog).not.toHaveBeenCalled();
    const { ctx } = createPluginContext(manifest(["agent"]), backend, { appVersion: "1" });
    expect(await ctx.agent.catalog("/workspace")).toEqual([]);
    expect(backend.agentCatalog).toHaveBeenCalledWith("/workspace");
    await ctx.agent.start({ engine: "codex", prompt: "inspect", workspacePath: "/workspace", readOnly: true });
    expect(backend.bridgeInvoke).toHaveBeenCalledWith("plugin_agent_start", expect.objectContaining({ readOnly: true }));
    backend.agentCatalog.mockRejectedValueOnce(new Error("engine probe failed"));
    await expect(ctx.agent.catalog("/workspace")).rejects.toThrow("engine probe failed");
    await expect(ctx.bridge.invoke("list_engines")).rejects.toThrow(/unknown bridge/);
  });

  it("workspaces.list is gated by host:workspace and projects the store rows", async () => {
    const { useChatStore } = await import("@/features/chat/store");
    const previous = useChatStore.getState().workspaces;
    useChatStore.setState({
      workspaces: [
        {
          id: "w1",
          path: "/Users/me/proj",
          name: "proj",
          lastOpenedAt: 17,
          sortOrder: null,
          groupId: "g1",
          meta: { secret: "must-not-leak" },
        },
        {
          id: "w2",
          path: "/Users/me/proj-worktrees/pr-1",
          name: "pr-1",
          lastOpenedAt: null,
          sortOrder: 2,
          groupId: null,
          kind: "worktree",
          parentId: "w1",
          meta: { worktree: { branch: "pr-1" } },
        },
      ],
    });
    try {
      const backend = fakeStorage();
      const { ctx } = createPluginContext(manifest(["host:workspace"]), backend, { appVersion: "1" });
      await expect(ctx.workspaces.list()).resolves.toEqual([
        { id: "w1", path: "/Users/me/proj", name: "proj", groupId: "g1", lastOpenedAt: 17 },
        {
          id: "w2",
          path: "/Users/me/proj-worktrees/pr-1",
          name: "pr-1",
          kind: "worktree",
          groupId: null,
          parentId: "w1",
          lastOpenedAt: null,
          // meta.worktree 的公开部分（分支/来源 PR）另外投影出来
          worktree: { branch: "pr-1" },
        },
      ]);
      // meta 是宿主/其它插件的私有载荷，不进读接口
      const rows = await ctx.workspaces.list();
      expect(rows.every((row) => !("meta" in row))).toBe(true);
    } finally {
      useChatStore.setState({ workspaces: previous });
    }
  });

  it("workspaces.list throws without host:workspace", () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["storage"]), backend, { appVersion: "1" });
    expect(() => ctx.workspaces.list()).toThrow(/host:workspace/);
  });

  it("worktrees.create is gated by host:worktree and delegates with the plugin id", async () => {
    const bridge = await import("./worktree-bridge");
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["host:worktree"]), backend, { appVersion: "1" });
    const def = {
      repoPath: "/Users/me/proj",
      parentWorkspaceId: "w1",
      branch: "pr-9-x",
      prNumber: 9,
    };
    await expect(ctx.worktrees.create(def)).resolves.toEqual({ worktreePath: "/x" });
    expect(bridge.createPluginWorktree).toHaveBeenCalledWith("test-plugin", def);
  });

  it("worktrees.create throws without host:worktree", () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["host:workspace"]), backend, { appVersion: "1" });
    expect(() =>
      ctx.worktrees.create({ repoPath: "/r", parentWorkspaceId: "w", branch: "b" }),
    ).toThrow(/host:worktree/);
  });

  it("sessions.startRun / interruptRun are gated by host:session and delegate", async () => {
    const bridge = await import("./session-run-bridge");
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["host:session"]), backend, { appVersion: "1" });
    expect(ctx.sessions.supportsResume).toBe(true);
    const def = { engine: "pi", prompt: "review", workspacePath: "/w", sessionId: "existing" };
    await expect(ctx.sessions.startRun(def)).resolves.toEqual({ runId: "run-1", sessionId: "sess-1" });
    expect(bridge.startPluginChatRun).toHaveBeenCalledWith("test-plugin", def);
    await expect(
      ctx.sessions.interruptRun({ engine: "pi", workspacePath: "/w", sessionId: "sess-1" }),
    ).resolves.toBeUndefined();
    expect(bridge.interruptPluginChatRun).toHaveBeenCalledWith("test-plugin", {
      engine: "pi",
      workspacePath: "/w",
      sessionId: "sess-1",
    });
  });

  it("sessions.startRun throws without host:session", () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["agent"]), backend, { appVersion: "1" });
    expect(() => ctx.sessions.startRun({ engine: "pi", prompt: "p", workspacePath: "/w", sessionId: "existing" })).toThrow(
      /host:session/,
    );
    expect(() => ctx.sessions.interruptRun({ engine: "pi", workspacePath: "/w" })).toThrow(
      /host:session/,
    );
  });

  it("events.on delivers bus emissions and the disposer unsubscribes", () => {
    const { ctx } = createPluginContext(manifest(["events"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const seen: unknown[] = [];
    const dispose = ctx.events.on("t://opic", (d) => seen.push(d));
    pluginBus.emit("t://opic", 1);
    dispose();
    pluginBus.emit("t://opic", 2);
    expect(seen).toEqual([1]);
  });

  it("events.emit is confined to the plugin's own and shared plugin- topics", () => {
    const { ctx } = createPluginContext(manifest(["events"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    // Own namespace and shared plugin-* topics are fine.
    const seen: unknown[] = [];
    const offOwn = pluginBus.on("plugin:test-plugin:ping", (d) => seen.push(d));
    const offShared = pluginBus.on("plugin-config://changed", (d) => seen.push(d));
    ctx.events.emit("plugin:test-plugin:ping", 1);
    ctx.events.emit("plugin-config://changed", { pluginId: "test-plugin", key: "k", value: 2 });
    expect(seen).toEqual([1, { pluginId: "test-plugin", key: "k", value: 2 }]);
    offOwn();
    offShared();

    // Host topics and other plugins' namespaces throw.
    expect(() => ctx.events.emit("usage://updated", {})).toThrow(/may not emit/);
    expect(() => ctx.events.emit("composer://draft", {})).toThrow(/may not emit/);
    expect(() => ctx.events.emit("plugin:other-plugin:ping", 1)).toThrow(/may not emit/);
  });

  it("gates hook groups precisely, tracks registrations, and disposal stops delivery", async () => {
    const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() => denied.ctx.hooks.registerSessionHooks({})).toThrow(/session\.lifecycle\.read/);
    expect(() => denied.ctx.hooks.registerTurnHooks({ onRuntimeEvent: () => {} })).toThrow(
      /runtime\.events\.read/,
    );
    expect(() =>
      createPluginContext(manifest(["runtime.events.read"]), fakeStorage(), {
        appVersion: "1.0.0",
      }).ctx.hooks.registerTurnHooks({ beforeTurn: () => undefined }),
    ).toThrow(/prompt\.contribute\.internal/);
    expect(() => denied.ctx.hooks.registerRuntimeSwitchHooks({})).toThrow(
      /runtime\.switch\.observe/,
    );

    const sessionSeen = vi.fn();
    const runtimeSeen = vi.fn();
    const handle = createPluginContext(
      manifest(["session.lifecycle.read", "runtime.events.read"]),
      fakeStorage(),
      { appVersion: "1.0.0" },
    );
    const stopSession = handle.ctx.hooks.registerSessionHooks({ onCreated: sessionSeen });
    const stopTurn = handle.ctx.hooks.registerTurnHooks({ onRuntimeEvent: runtimeSeen });
    expect(handle.disposers).toEqual([stopSession, stopTurn]);

    const base = {
      engine: "claude",
      sessionId: null,
      workspace: { id: "workspace-id", path: "C:/work" },
      occurredAt: "2026-09-13T00:00:00.000Z",
    } as const;
    dispatchSessionCreated(base);
    dispatchRuntimeEvent({
      eventId: "event-1",
      runId: "run-1",
      turnId: "turn-1",
      engine: base.engine,
      sessionId: base.sessionId,
      workspaceId: base.workspace.id,
      workspacePath: base.workspace.path,
      occurredAt: "2026-09-13T00:00:00.000Z",
      kind: "assistant-completed",
    });
    await Promise.resolve();
    expect(sessionSeen).toHaveBeenCalledTimes(1);
    expect(runtimeSeen).toHaveBeenCalledTimes(1);

    stopSession();
    stopTurn();
    dispatchSessionCreated(base);
    dispatchRuntimeEvent({
      eventId: "event-2",
      runId: "run-2",
      turnId: "turn-2",
      engine: base.engine,
      sessionId: base.sessionId,
      workspaceId: base.workspace.id,
      workspacePath: base.workspace.path,
      occurredAt: "2026-09-13T00:00:01.000Z",
      kind: "assistant-completed",
    });
    await Promise.resolve();
    expect(sessionSeen).toHaveBeenCalledTimes(1);
    expect(runtimeSeen).toHaveBeenCalledTimes(1);
  });

  it("composer.setDraft is gated by composer:draft and delegates with the plugin id", () => {
    const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() => denied.ctx.composer.setDraft("x")).toThrow(/composer:draft/);
    expect(setActiveComposerDraft).not.toHaveBeenCalled();

    const { ctx } = createPluginContext(manifest(["composer:draft"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    ctx.composer.setDraft("fix these");
    expect(setActiveComposerDraft).toHaveBeenCalledWith("test-plugin", "fix these");
  });
});

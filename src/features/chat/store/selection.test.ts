import { describe, expect, it } from "vitest";

import type { ActiveSession } from "./persistence";
import { sessionLaunchModel, sessionSelection, type SelectionState } from "./selection";
import type { SessionState } from "./stream";

const WORKSPACE = "D:\\work";

function tab(overrides: Partial<ActiveSession> = {}): ActiveSession {
  return {
    engine: "pi",
    sessionId: "s-1",
    workspacePath: WORKSPACE,
    ...overrides,
  };
}

function state(overrides: Partial<SelectionState> = {}): SelectionState {
  return {
    active: tab(),
    openTabs: [tab()],
    bySession: {},
    providers: {},
    models: {},
    sessions: [],
    ...overrides,
  };
}

function session(
  overrides: Partial<
    Pick<SessionState, "activeProvider" | "activeModel" | "messages" | "requestedModel">
  > = {},
): Pick<SessionState, "activeProvider" | "activeModel" | "messages" | "requestedModel"> {
  return { messages: [], ...overrides };
}

describe("sessionSelection", () => {
  it("ignores reported aliases while keeping a saved request including an empty default selector", () => {
    for (const model of ["request-model", ""]) {
      expect(sessionSelection(state({
        bySession: { "pi/s-1": session({ requestedModel: model, activeModel: "served-alias" }) },
        models: { pi: "desktop-model" },
      }), "pi", "s-1", WORKSPACE).model).toBe(model || null);
    }
  });

  it("isolates remote metadata and still honors an explicitly bound session", () => {
    const remote = state({
      sessions: [{ engine: "pi", sessionId: "s-1", workspacePath: WORKSPACE, remote: true }],
      models: { pi: "desktop-model" }, providers: { pi: "desktop-channel" },
    });
    expect(sessionSelection(remote, "pi", "s-1", WORKSPACE)).toEqual({ provider: null, model: null });
    remote.sessions[0] = { ...remote.sessions[0], provider: "explicit", model: "explicit-model" };
    expect(sessionSelection(remote, "pi", "s-1", WORKSPACE)).toEqual({ provider: "explicit", model: "explicit-model" });
  });

  it("does not inherit the remote workspace model after an explicit provider is selected", () => {
    const remote = state({
      sessions: [{ engine: "pi", sessionId: "s-1", workspacePath: WORKSPACE, remote: true }],
      workspaces: [{ path: WORKSPACE, meta: { wsl: {} } }],
      workspaceModels: { [WORKSPACE]: { pi: "workspace-default" } },
      bySession: { "pi/s-1": session({ activeProvider: "explicit-channel", requestedModel: "channel-model" }) },
    });

    expect(sessionSelection(remote, "pi", "s-1", WORKSPACE)).toEqual({
      provider: "explicit-channel",
      model: "channel-model",
    });
    remote.bySession["pi/s-1"] = session({ activeProvider: "explicit-channel" });
    expect(sessionSelection(remote, "pi", "s-1", WORKSPACE)).toEqual({ provider: "explicit-channel", model: null });
  });

  it("uses the remote workspace default only while the session has no explicit provider", () => {
    const activeTab = tab();
    const remote = state({
      sessions: [{ engine: "pi", sessionId: "s-1", workspacePath: WORKSPACE, remote: true }],
      providers: { pi: "desktop-channel" },
      models: { pi: "desktop-model" },
      workspaceModels: { [WORKSPACE]: { pi: "workspace-model" } },
    });

    expect(sessionLaunchModel(remote, activeTab)).toBe("workspace-model");

    remote.bySession["pi/s-1"] = session({ activeProvider: "explicit-channel" });
    expect(sessionLaunchModel(remote, activeTab)).toBeUndefined();

    remote.bySession["pi/s-1"] = session({ activeProvider: "explicit-channel", requestedModel: "user-selected-model" });
    expect(sessionLaunchModel(remote, activeTab)).toBe("user-selected-model");
  });

  it("reports the engine's own settings as a null provider", () => {
    const selection = sessionSelection(
      state({
        bySession: {
          "pi/s-1": session({
            activeProvider: "__local_settings_json__",
            activeModel: "deepseek/deepseek-flash",
            requestedModel: "deepseek/deepseek-flash",
          }),
        },
        providers: { pi: "__local_settings_json__" },
      }),
      "pi",
      "s-1",
      WORKSPACE,
    );

    expect(selection).toEqual({
      provider: null,
      model: "deepseek/deepseek-flash",
    });
  });

  it("reports the concrete channel a native session runs with", () => {
    const selection = sessionSelection(
      state({
        bySession: {
          "pi/s-1": session({
            activeProvider: "channel-1",
            activeModel: "deepseek/deepseek-flash",
            requestedModel: "deepseek/deepseek-flash",
          }),
        },
        providers: { pi: "channel-default" },
      }),
      "pi",
      "s-1",
      WORKSPACE,
    );

    expect(selection).toEqual({
      provider: "channel-1",
      model: "deepseek/deepseek-flash",
    });
  });

  it("uses a pending tab's own channel and model overrides", () => {
    const pending = tab({
      sessionId: null,
      provider: "channel-pending",
      model: "deepseek/deepseek-v4-pro",
    });
    const selection = sessionSelection(
      state({
        active: pending,
        openTabs: [pending],
        providers: { pi: "channel-default" },
        models: { pi: "default-model" },
      }),
      "pi",
      null,
      WORKSPACE,
    );

    expect(selection).toEqual({
      provider: "channel-pending",
      model: "deepseek/deepseek-v4-pro",
    });
  });

  it("falls back to the session row before the engine default", () => {
    const selection = sessionSelection(
      state({
        sessions: [
          {
            engine: "pi",
            sessionId: "s-1",
            provider: "__local_settings_json__",
            model: "deepseek/deepseek-v4-pro",
          },
        ],
        models: { pi: "engine-default-model" },
      }),
      "pi",
      "s-1",
      WORKSPACE,
    );

    expect(selection).toEqual({
      provider: null,
      model: "deepseek/deepseek-v4-pro",
    });
  });


  it("preserves a saved channel binding before history loads", () => {
    const selection = sessionSelection(
      state({
        sessions: [{ engine: "pi", sessionId: "s-1", provider: "missing-channel" }],
        providers: { pi: "channel-default" },
        models: { pi: "default-model-from-another-channel" },
      }),
      "pi",
      "s-1",
      WORKSPACE,
    );
    expect(selection).toEqual({ provider: "missing-channel", model: null });
  });
  it("falls back to the engine defaults for a session without state", () => {
    const selection = sessionSelection(
      state({
        providers: { pi: "channel-default" },
        models: { pi: "deepseek/deepseek-flash" },
      }),
      "pi",
      "s-missing",
      WORKSPACE,
    );

    expect(selection).toEqual({
      provider: "channel-default",
      model: "deepseek/deepseek-flash",
    });
  });
});

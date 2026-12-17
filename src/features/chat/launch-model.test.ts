import * as fc from "fast-check";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type Message, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "./store";
import { sessionKey } from "./store/persistence";
import {
  EMPTY_SESSION,
  resolveLaunchModel,
  resolveSessionModel,
  runRouting,
} from "./store/stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    listPlanReviews: vi.fn(async () => []),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    rescanSessions: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const WS = "S:\\AIWorker\\demo";
const SID = "01a08ac1-a5b3-4a3f-9a4a-1ac1a08ac1a5";
const KEY = sessionKey("claude", SID, WS);
/** What the picker ran: the channel's own id (#1554). */
const PICKED = "deepseek-v4-1-flash";
/** What the engine reported running afterwards: the relay/gateway renamed it. */
const SERVED = "deepseek-v4-1-flash-code";

function row(model: string): Message {
  return { seq: 1, role: "assistant", text: "", ts: null, model };
}

function meta(model?: string): SessionMeta {
  return {
    engine: "claude",
    sessionId: SID,
    workspacePath: WS,
    filePath: "s.jsonl",
    fileSize: 1,
    fileMtimeMs: 1,
    title: "继续任务",
    preview: "",
    createdAt: 1,
    updatedAt: 2,
    messageCount: 2,
    pinned: false,
    customTitle: null,
    model: model ?? null,
    effort: null,
  };
}

/** The reporter's state after a turn that came back renamed: no explicit tab
 *  pick, the engine-reported name on the session and on the history row, our
 *  own record still pointing at what we actually sent. */
function renamedSession() {
  return {
    ...EMPTY_SESSION,
    activeModel: SERVED,
    requestedModel: PICKED,
    messages: [row(SERVED)],
  };
}

describe("launch model comes from the request side, never from what the engine reported", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    runRouting.clear();
    useChatStore.setState({
      openTabs: [],
      active: null,
      unseen: {},
      sessions: [],
      models: { claude: "" },
      bySession: {},
      streamingByKey: {},
    });
  });

  it("does not relaunch the renamed id a session was reported to run", () => {
    // The old chain (display-oriented) walks into the served name — this is
    // exactly why it must not feed the launch model.
    expect(resolveSessionModel({ engine: "claude" }, renamedSession(), "claude")).toBe(SERVED);
    // The launch value keeps the id we sent, so the request stays resolvable.
    expect(resolveLaunchModel({ engine: "claude" }, renamedSession(), "claude")).toBe(PICKED);
  });

  it("an explicit pick still wins over both records", () => {
    expect(
      resolveLaunchModel({ engine: "claude", model: "opus" }, renamedSession(), "claude"),
    ).toBe("opus");
  });

  it("continuing a conversation keeps running that conversation's model", () => {
    const session = { ...EMPTY_SESSION, requestedModel: "relay/kimi-k3", messages: [row("k3")] };
    expect(resolveLaunchModel({ engine: "claude" }, session, "claude")).toBe("relay/kimi-k3");
  });

  it("falls back to the engine default for a session with nothing recorded", () => {
    expect(resolveLaunchModel({ engine: "claude" }, undefined, "sonnet")).toBe("sonnet");
    expect(resolveLaunchModel({ engine: "claude" }, { ...EMPTY_SESSION }, "sonnet")).toBe("sonnet");
  });

  it("passes picker selectors through untouched, including unknown providers", () => {
    // No rewriting, no suffix handling, no throw: the value the picker names
    // is what the CLI receives, for every provider the app does not know.
    for (const id of ["deepseek-v4-1-flash", "relay/x[1m]", "acme/opus-5", ""]) {
      const session = { ...EMPTY_SESSION, requestedModel: id };
      expect(resolveLaunchModel({ engine: "acme" }, session, undefined)).toBe(id || undefined);
    }
  });

  it("never launches a name only the engine reported", () => {
    // A session with no request-side record left: the reported name is the
    // only thing in state, and it must still not become `--model`.
    const session = {
      ...EMPTY_SESSION,
      activeModel: SERVED,
      reportedModel: SERVED,
      messages: [row(SERVED)],
    };
    expect(resolveLaunchModel({ engine: "claude" }, session, "claude")).toBe("claude");
  });

  it("does not use a history-only model after reopening an old session", () => {
    // `reportedModel` is runtime-only. After a restart, a historical row is
    // not enough evidence that its model id is accepted as a launch selector.
    const reopened = {
      ...EMPTY_SESSION,
      activeModel: SERVED,
      messages: [row(SERVED)],
    };
    expect(resolveLaunchModel({ engine: "claude" }, reopened, "claude")).toBe("claude");
  });

  it("keeps launch choices independent of engine reports and multi-turn history (#1554)", () => {
    const id = fc.stringMatching(/^[a-z][a-z0-9-]{0,15}$/);
    const state = fc.record({
      requestedModel: id,
      engineDefault: fc.option(id, { nil: undefined }),
      activeModel: fc.option(id),
      reportedModel: fc.option(id),
      history: fc.array(id, { maxLength: 12 }),
    });
    fc.assert(
      fc.property(state, ({ history, engineDefault, ...models }) => {
        const tab = { engine: "claude" };
        const messages = history.map((name, i) => ({ ...row(name), seq: i + 1 }));
        const session = { ...models, messages };
        const unrecorded = { ...session, requestedModel: null };
        expect(resolveLaunchModel(tab, unrecorded, engineDefault)).toBe(engineDefault);
        expect(resolveLaunchModel(tab, session, engineDefault)).toBe(session.requestedModel);
        // A user can explicitly pick a selector ending in the gateway's suffix.
        const model = `${session.requestedModel}-code`;
        expect(resolveLaunchModel({ ...tab, model }, session, engineDefault)).toBe(model);
      }),
      { seed: 1554, numRuns: 100 },
    );
  });

  it("does not backfill the default channel's model into another channel", () => {
    const defaultModel = "chan-b\u001ffast";
    expect(
      resolveLaunchModel(
        {
          engine: "codex",
          sessionId: "s1",
          provider: "__local_settings_json__",
        },
        undefined,
        defaultModel,
        "chan-b",
      ),
    ).toBeUndefined();
    expect(
      resolveLaunchModel(
        { engine: "codex", sessionId: "s1" },
        { requestedModel: null, activeProvider: "chan-a" },
        defaultModel,
        "chan-b",
      ),
    ).toBeUndefined();
    expect(
      resolveLaunchModel(
        {
          engine: "codex",
          sessionId: "s1",
          provider: "chan-b",
        },
        undefined,
        defaultModel,
        "chan-b",
      ),
    ).toBe(defaultModel);
  });

  it("continues an imported history-only chat with the picker default", async () => {
    useChatStore.setState({ models: { claude: "sonnet" }, sessions: [meta()] });
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [row("opus")], nextBefore: null, subagentHistory: [],
    });
    await useChatStore.getState().selectSession("claude", SID, WS);
    await useChatStore.getState().send("继续", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ model: "sonnet" }));
    expect(ipc.rememberSessionModel).toHaveBeenCalledWith("claude", SID, "sonnet");
    expect(useChatStore.getState().bySession[KEY].messages[0].model).toBe("opus");
  });

  it("sends and remembers the request-side id after the engine renamed the model", async () => {
    const tab = { engine: "claude", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      sessions: [meta(PICKED)],
      active: tab,
      openTabs: [tab],
      bySession: { [KEY]: renamedSession() },
    });

    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: PICKED }),
    );
    expect(vi.mocked(ipc.rememberSessionModel)).toHaveBeenCalledWith("claude", SID, PICKED);
  });
});

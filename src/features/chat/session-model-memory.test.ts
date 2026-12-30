import { modelFixture, SID, WS } from "./model-memory-test-fixture";
import { deps } from "./chat-turn-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { sessionLaunchModel, sessionProvider } from "./store/selection";
import { EMPTY_SESSION, resolveSessionModel, resolveSessionEffort, runRouting, settledRuns } from "./store/stream";

const { meta, reset } = modelFixture("omp", "千刀哥-cc/claude-opus-5");
const KEY = sessionKey("omp", SID, WS);
/** What the picker itself sent: the provider is part of the id. */
const SENT = "agentrouter qunyou/deepseek-v4-flash";

describe("a session's provider and model memory", () => {
  beforeEach(() => {
    reset();
    runRouting.clear();
    settledRuns.clear();
  });

  const baseline = { ...meta("old-model"), provider: "A", modelStamp: "9007199254740992" };

  it.each(["refreshSessions", "refreshEngines"] as const)("ignores a %s snapshot predating a successful channel switch", async (method) => {
    await chooseModel();
    const list = Promise.withResolvers<SessionMeta[]>();
    vi.mocked(ipc.listSessions).mockReturnValueOnce(list.promise);
    const reading = useChatStore.getState()[method]();
    try {
      await useChatStore.getState().setProvider("omp", "B");
    } finally {
      list.resolve([{ ...baseline, title: "updated transcript" }]);
      await reading;
    }
    const state = useChatStore.getState();
    expect(state.sessions[0]).toMatchObject({ title: "updated transcript", provider: "B", model: "" });
    await state.send("after switch", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ providerId: "B", model: null }));
  });

  it("rejects the old A selector across A → B → A but accepts a later A write", async () => {
    const get = useChatStore.getState;
    await chooseModel();
    const list = Promise.withResolvers<SessionMeta[]>();
    vi.mocked(ipc.listSessions).mockReturnValueOnce(list.promise);
    const reading = get().refreshSessions();
    await get().setProvider("omp", "B");
    await get().setProvider("omp", "A");
    list.resolve([{ ...baseline, modelStamp: "9007199254740993", title: "renamed" }]);
    await reading;
    expect(get().sessions[0]).toMatchObject({ provider: "A", model: "", modelStamp: null, title: "renamed" });
    expect(sessionLaunchModel(get(), get().active!)).toBe("");
    await refresh({ ...baseline, model: "later-A", modelStamp: "9007199254740994" });
    await get().send("next", []);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ providerId: "A", model: "later-A" }));
  });

  it("treats absent and null provider fields as the same unbound snapshot during a switch", async () => {
    await chooseModel("chosen", { ...baseline, provider: undefined });
    const list = Promise.withResolvers<SessionMeta[]>();
    vi.mocked(ipc.listSessions).mockReturnValueOnce(list.promise);
    const reading = useChatStore.getState().refreshSessions();
    try {
      await useChatStore.getState().setProvider("omp", "B");
    } finally {
      list.resolve([{ ...baseline, provider: null }]);
      await reading;
    }
    const state = useChatStore.getState();
    expect(state.sessions[0]).toMatchObject({ provider: "B", model: "" });
    await state.send("after switch", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ providerId: "B", model: null }));
  });

  it("uses a whitelist repair for a bound session even before its saved model refreshes", async () => {
    await chooseModel("removed");
    const state = useChatStore.getState();
    state.resetTabModel(state.active!, "allowed", "A");
    await state.send("after repair", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ providerId: "A", model: "allowed" }));
  });
  async function chooseModel(model = "new-model", saved: SessionMeta = baseline) {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      active: tab, openTabs: [tab], sessions: [saved],
      bySession: { [KEY]: { ...EMPTY_SESSION, activeProvider: "A", requestedModel: saved.model } },
    });
    await useChatStore.getState().setModel("omp", model);
  }

  async function refresh(saved: SessionMeta) {
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([saved]);
    await useChatStore.getState().refreshSessions();
    return useChatStore.getState();
  }

  it.each((["refreshSessions", "refreshEngines"] as const).flatMap(method =>
    [true, false].map(streaming => ({ method, streaming })),
  ))("keeps m2 over an older $method read (picked while streaming: $streaming)", async ({ method, streaming }) => {
    const get = useChatStore.getState;
    const saved = { ...baseline, model: "m1" };
    await chooseModel("m1", saved);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "first", sessionId: SID });
    await get().send("first", []);
    const finish = () => handleEngineEvents([{
      runId: "first", sessionId: SID, engine: "omp", seq: 1, kind: "done", data: { usage: null },
    }], deps());
    if (!streaming) finish();
    const list = Promise.withResolvers<SessionMeta[]>();
    vi.mocked(ipc.listSessions).mockReturnValueOnce(list.promise);
    const read = get()[method]();
    expect(get().bySession[KEY].streaming).toBe(streaming);
    await get().setModel("omp", "m2");
    const stale = { ...saved, modelStamp: "9007199254740993", title: "new title", messageCount: 4 };
    const other = { ...stale, sessionId: "neighbor", model: "independent" };
    list.resolve([stale, other]);
    await read;
    expect(get().sessions[0]).toMatchObject({ ...saved, title: stale.title, messageCount: 4 });
    expect(get().sessions[1]).toEqual(other);
    expect(get().bySession[KEY].localModelPick).toEqual({
      provider: "A", model: "m2", baseStamp: saved.modelStamp, baseModel: "m1",
    });
    expect(get().openTabs[0].model).toBe("m2");
    if (streaming) finish();
    expect(sessionLaunchModel(get(), get().active!)).toBe("m2");
    await get().send("second", []);
    expect(vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.model)).toEqual(["m1", "m2"]);
    expect(ipc.rememberSessionModel).toHaveBeenLastCalledWith("omp", SID, "m2", "A");
    const next = await refresh({ ...stale, model: "m2", modelStamp: "9007199254740994" });
    expect(next.bySession[KEY].localModelPick).toBeUndefined();
    expect(next.sessions[0].model).toBe("m2");
  });

  it.each(["receipt", "session event"])("persists m2 before the first binding reaches the list (%s first)", async first => {
    const get = useChatStore.getState;
    const tab = { engine: "omp", sessionId: null, workspacePath: WS, provider: "A", model: "m1" };
    useChatStore.setState({ active: tab, openTabs: [tab] });
    let saved: SessionMeta | undefined;
    const bind = vi.mocked(ipc.bindSessionProviderIfAbsent);
    bind.mockImplementationOnce(async (_engine, _session, provider, model) => {
      saved = { ...baseline, provider, model, modelStamp: "1" };
      return true;
    });
    vi.mocked(ipc.rememberSessionModel).mockImplementationOnce(async (_engine, _session, model, provider) => {
      if (saved && provider === saved.provider) saved = { ...saved, model, modelStamp: "2" };
    });
    const response = Promise.withResolvers<void>();
    const send = vi.mocked(ipc.sendMessage);
    send.mockImplementationOnce(async ({ runId }) => {
      await response.promise;
      return { runId: runId!, sessionId: SID };
    });
    const pending = get().send("first", []);
    await vi.waitFor(() => expect(send).toHaveBeenCalledOnce());
    const runId = send.mock.calls[0][0].runId!;
    const event = { runId, sessionId: null, engine: "omp", seq: 1, kind: "session" as const, data: SID };
    if (first === "session event") handleEngineEvents([event, event], deps());
    response.resolve();
    await pending;
    if (first === "receipt") handleEngineEvents([event, event], deps());
    const finish = (runId: string) => handleEngineEvents([{
      runId, sessionId: SID, engine: "omp", seq: 2, kind: "done", data: { usage: null },
    }], deps());
    finish(runId);
    expect(bind).toHaveBeenCalledExactlyOnceWith("omp", SID, "A", "m1");
    expect(saved).toMatchObject({ provider: "A", model: "m1" });
    expect(get().sessions.find(row => row.sessionId === SID)?.provider == null).toBe(true);
    await get().setModel("omp", "m2");
    send.mockResolvedValueOnce({ runId: "second", sessionId: SID });
    await get().send("second", []);
    finish("second");
    expect(saved).toMatchObject({ provider: "A", model: "m2" });
    expect(bind).toHaveBeenCalledTimes(1);
    await refresh(saved!);
    expect(get().sessions[0].model).toBe("m2");
    get().closeTab("omp", SID, WS);
    await get().selectSession("omp", SID, WS);
    expect(sessionLaunchModel(get(), get().active!)).toBe("m2");
    await get().send("third", []);
    expect(send.mock.calls.map(([request]) => request.model)).toEqual(["m1", "m2", "m2"]);
    expect(send.mock.calls.map(([request]) => request.providerId)).toEqual(["A", "A", "A"]);
  });

  it("keeps a pick for consecutive sends through stale refreshes and retires it on confirmation", async () => {
    await chooseModel();
    const pick = { provider: "A", model: "new-model", baseModel: "old-model", baseStamp: baseline.modelStamp };
    expect(useChatStore.getState().bySession[KEY].localModelPick).toEqual(pick);
    for (const [index, saved] of [
      { ...baseline, updatedAt: 999 },
      { ...baseline, model: "older-model", modelStamp: "9007199254740991" },
    ].entries()) {
      const state = await refresh(saved);
      expect(state.bySession[KEY].localModelPick).toEqual(pick);
      expect(sessionLaunchModel(state, state.active!)).toBe("new-model");
      const runId = `new-model-${index}`;
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: SID });
      await state.send("continue", []);
      handleEngineEvents([{ runId, sessionId: SID, engine: "omp", seq: 1, kind: "done", data: { usage: null } }], deps());
      expect(useChatStore.getState().bySession[KEY].streaming).toBe(false);
    }
    expect(vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.model)).toEqual(["new-model", "new-model"]);
    const confirmed = await refresh({ ...baseline, model: "new-model", modelStamp: "9007199254740993" });
    expect(confirmed.bySession[KEY].localModelPick).toBeUndefined();
    expect(sessionLaunchModel(confirmed, confirmed.active!)).toBe("new-model");
    const late = await refresh({ ...baseline, title: "new title", updatedAt: 1000 });
    expect(late.sessions[0]).toMatchObject({ title: "new title", model: "new-model", modelStamp: "9007199254740993" });
    expect(sessionLaunchModel(late, late.active!)).toBe("new-model");
    const external = await refresh({ ...baseline, model: "external-model", modelStamp: "9007199254740994" });
    expect(sessionLaunchModel(external, external.active!)).toBe("external-model");
  });

  it.each([
    { provider: "A", model: "external-model", modelStamp: "9007199254740993" },
    { provider: "A", model: "old-model", modelStamp: "9007199254740993" },
    { provider: "B", model: "b-model", modelStamp: "1" },
    { provider: "B", model: null, modelStamp: null },
  ])("supersedes the pick with $provider/$model and clears both tab copies", async (next) => {
    await chooseModel();
    const state = await refresh({ ...baseline, ...next });
    expect(state.bySession[KEY].localModelPick).toBeUndefined();
    expect(state.active?.model).toBeUndefined();
    expect(state.openTabs[0].model).toBeUndefined();
    expect(sessionProvider(state, state.active!)).toBe(next.provider);
    await state.send("next", []);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      providerId: next.provider, model: next.model,
    }));
  });

  it("clears the pending pick and its clock on a manual native channel switch", async () => {
    await chooseModel();
    await useChatStore.getState().setProvider("omp", "B");
    const state = useChatStore.getState();
    expect(state.bySession[KEY].localModelPick).toBeUndefined();
    expect(state.sessions[0]).toMatchObject({ provider: "B", model: "", modelStamp: null });
    expect(sessionLaunchModel(state, state.active!)).toBe("");
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it("uses the captured model for legacy rows and preserves an explicit empty selection", async () => {
    const legacy = { ...baseline, modelStamp: undefined };
    await chooseModel("", legacy);
    const state = await refresh({ ...legacy, updatedAt: 999 });
    expect(sessionLaunchModel(state, state.active!)).toBe("");
    await state.send("use default", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ providerId: "A", model: null }));
    handleEngineEvents([{ runId: "run-1", sessionId: SID, engine: "omp", seq: 1, kind: "done", data: { usage: null } }], deps());
    const changed = await refresh({ ...legacy, model: "external" });
    expect(changed.bySession[KEY].localModelPick).toBeUndefined();
    expect(sessionLaunchModel(changed, changed.active!)).toBe("external");
  });

  it("reconciles engine refreshes without changing the running request", async () => {
    await chooseModel();
    await useChatStore.getState().send("running", []);
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...baseline, provider: "B", model: "b-model" }]);
    await useChatStore.getState().refreshEngines();
    const state = useChatStore.getState();
    expect(state.bySession[KEY].localModelPick).toBeUndefined();
    expect(sessionProvider(state, state.active!)).toBe("A");
    expect(sessionLaunchModel(state, state.active!)).toBe("new-model");
    handleEngineEvents([{ runId: "run-1", sessionId: SID, engine: "omp", seq: 1, kind: "done", data: { usage: null } }], deps());
    const idle = useChatStore.getState();
    expect(sessionProvider(idle, idle.active!)).toBe("B");
    expect(sessionLaunchModel(idle, idle.active!)).toBe("b-model");
  });

  it("adopts the model we remembered when the session is opened", async () => {
    useChatStore.setState({ sessions: [meta(SENT)] });

    await useChatStore.getState().selectSession("omp", SID, WS);

    const session = useChatStore.getState().bySession[KEY]!;
    // The engine's transcript only carries the bare name; without this the
    // chip showed the engine default and the next send ran that instead.
    expect(session.activeModel).toBe(SENT);
  });

  it("falls back to the engine default for a session we never sent to", async () => {
    useChatStore.setState({ sessions: [meta()] });

    await useChatStore.getState().selectSession("omp", SID, WS);

    expect(useChatStore.getState().bySession[KEY]!.activeModel ?? null).toBeNull();
  });

  it("remembers the resolved model on a send into an existing session", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      sessions: [meta(SENT)],
      active: tab,
      openTabs: [tab],
      bySession: { [KEY]: { ...EMPTY_SESSION, activeModel: SENT, requestedModel: SENT } },
    });

    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.rememberSessionModel)).toHaveBeenCalledWith("omp", SID, SENT);
    expect(resolveSessionModel(tab, useChatStore.getState().bySession[KEY], "default/x")).toBe(SENT);
  });

  it("remembers a brand-new session's model once the engine names it", async () => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS };
    useChatStore.setState({ active: tab, openTabs: [tab] });

    await useChatStore.getState().send("继续", []);
    // No id yet: nothing to file the model under.
    expect(vi.mocked(ipc.rememberSessionModel)).not.toHaveBeenCalled();

    handleEngineEvents(
      [{ runId: "run-1", sessionId: null, engine: "omp", seq: 1, kind: "session", data: SID }],
      deps(),
    );

    expect(vi.mocked(ipc.rememberSessionModel)).toHaveBeenCalledWith(
      "omp",
      SID,
      useChatStore.getState().models.omp,
    );
  });

  it("keeps the qualified model when the engine reports the bare name", () => {
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION, activeModel: SENT } },
    });

    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 1, kind: "model", data: "deepseek-v4-flash" }],
      deps(),
    );
    expect(useChatStore.getState().bySession[KEY]!.activeModel).toBe(SENT);

    // A genuinely different model still lands.
    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 2, kind: "model", data: "glm-5.3" }],
      deps(),
    );
    expect(useChatStore.getState().bySession[KEY]!.activeModel).toBe("glm-5.3");
  });

  it("does not replace the request selector when a relay reports its response model", () => {
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION, activeModel: SENT, requestedModel: SENT } },
    });

    handleEngineEvents(
      [{ runId: "run-relay", sessionId: SID, engine: "omp", seq: 1, kind: "model", data: "deepseek-v4-flash-code" }],
      deps(),
    );

    const session = useChatStore.getState().bySession[KEY]!;
    expect(session.activeModel).toBe("deepseek-v4-flash-code");
    expect(session.requestedModel).toBe(SENT);
  });

  it("tracks the effort the run actually reports, ignoring blanks and repeats", () => {
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION, activeEffort: "medium" } },
    });

    // The engine's own report wins over the launch-time value.
    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 1, kind: "effort", data: "high" }],
      deps(),
    );
    expect(useChatStore.getState().bySession[KEY]!.activeEffort).toBe("high");

    // A repeat of the same level is a no-op: the store object is untouched.
    const before = useChatStore.getState().bySession;
    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 2, kind: "effort", data: "high" }],
      deps(),
    );
    expect(useChatStore.getState().bySession).toBe(before);

    // Blank payloads never clear the known level.
    handleEngineEvents(
      [{ runId: "run-2", sessionId: SID, engine: "omp", seq: 3, kind: "effort", data: "  " }],
      deps(),
    );
    expect(useChatStore.getState().bySession[KEY]!.activeEffort).toBe("high");
  });

  it("adopts the reasoning level this session ran when it is opened", async () => {
    useChatStore.setState({ sessions: [meta(SENT, "xhigh")] });

    await useChatStore.getState().selectSession("omp", SID, WS);

    // The reported gap: reopening showed (and sent) the engine default.
    expect(useChatStore.getState().bySession[KEY]!.activeEffort).toBe("xhigh");
  });

  it("sends the session's level, not the engine default, and remembers it", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [KEY]: { ...EMPTY_SESSION, activeEffort: "xhigh" } },
      efforts: { omp: "medium" },
    });

    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ effort: "xhigh" }),
    );
    expect(vi.mocked(ipc.rememberSessionEffort)).toHaveBeenCalledWith("omp", SID, "xhigh");
    expect(
      resolveSessionEffort(tab, useChatStore.getState().bySession[KEY], "medium"),
    ).toBe("xhigh");
  });

  it("uses a refreshed session effort after another client changes it", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      sessions: [meta(SENT, "xhigh")],
      engines: [],
      bySession: { [KEY]: { ...EMPTY_SESSION, activeEffort: "xhigh" } },
      efforts: { omp: "medium" },
    });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([meta(SENT, "low")]);

    await useChatStore.getState().refreshSessions();
    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ effort: "low" }),
    );
  });

  it("keeps a running Claude model when session refresh returns its saved alias", async () => {
    const tab = { engine: "claude", sessionId: SID, workspacePath: WS, model: "haiku" };
    const key = sessionKey(tab.engine, SID, WS);
    const model = "gpt-6-astra-cc-format[1m]";
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      engines: [],
      bySession: { [key]: { ...EMPTY_SESSION, activeModel: model, streaming: true } },
    });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta("haiku"), engine: "claude" }]);

    await useChatStore.getState().refreshSessions();

    expect(useChatStore.getState().bySession[key]!.activeModel).toBe(model);
    expect(useChatStore.getState().openTabs[0].model).toBe("haiku");
  });

  it("falls back to the engine default when the session never recorded a level", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [KEY]: { ...EMPTY_SESSION } },
      efforts: { omp: "medium" },
    });

    await useChatStore.getState().send("继续", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ effort: "medium" }),
    );
  });

  it("files a brand-new session's level once the engine names it", async () => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS, effort: "high" as const };
    useChatStore.setState({ active: tab, openTabs: [tab], efforts: {} });

    await useChatStore.getState().send("继续", []);
    // No id yet: nothing to file the level under.
    expect(vi.mocked(ipc.rememberSessionEffort)).not.toHaveBeenCalled();

    handleEngineEvents(
      [{ runId: "run-1", sessionId: null, engine: "omp", seq: 1, kind: "session", data: SID }],
      deps(),
    );

    expect(vi.mocked(ipc.rememberSessionEffort)).toHaveBeenCalledWith("omp", SID, "high");
  });
});

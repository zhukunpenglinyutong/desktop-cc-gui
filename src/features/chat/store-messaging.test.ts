import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SendResult, type SessionMeta } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { interruptFromUi, sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION, hasUnackedSend, runRouting, routeRun, settledRuns } from "./store/stream";
import { EMPTY_ATTACHMENTS } from "./store/attachments";
import { listenEngineEvents } from "@/lib/events";
import { handleEngineEvents } from "./store/engine-events";
import { registerRuntimeSwitchHooks, registerTurnHooks } from "@/features/plugins/runtime/hooks";

describe("stop during an in-flight send", () => {
  beforeEach(resetStore);

  it("kills the run when Stop is pressed before sendMessage resolves", async () => {
    // Existing resumed session: the tab already carries a native id, so the
    // send takes the run-routing branch (no id adoption).
    const tab = { engine: "omp", sessionId: "sess-42", workspacePath: WS };
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });

    // Hold the actual launch open so Stop precedes its acknowledgement.
    const { promise, resolve: resolveSend } = Promise.withResolvers<{
      runId: string;
      sessionId: string | null;
    }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(promise);

    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    // User presses Stop mid-flight.
    await useChatStore.getState().interrupt();
    expect(useChatStore.getState().bySession["omp/sess-42"]?.interrupted).toBe(
      true,
    );
    // The stop could not have killed anything yet: no run id existed.
    expect(vi.mocked(ipc.interruptSession)).not.toHaveBeenCalledWith("run-9");

    resolveSend({ runId: "run-9", sessionId: null });
    expect(await sending).toBe(false);

    // sendPrompt saw the interrupted flag once the ids materialized and
    // killed the run that Stop could not reach.
    expect(vi.mocked(ipc.interruptSession)).toHaveBeenCalledWith("run-9");
  });

  it.each(["false", "reject"])("keeps the active run and permits retry when session Stop %s", async (failure) => {
    const tab = { engine: "omp", sessionId: "stop-retry-session", workspacePath: WS };
    const key = "omp/stop-retry-session";
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "stop-retry-run", sessionId: tab.sessionId });
    await useChatStore.getState().send("keep running", []);
    expect(runRouting.get("stop-retry-run")).toBe(key);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);

    vi.mocked(ipc.interruptSession).mockImplementation(async () => failure === "false" ? false : Promise.reject(new Error("stop IPC unavailable")));
    await expect(useChatStore.getState().interrupt(tab)).rejects.toThrow("run_stop_failed");
    expect(useChatStore.getState().bySession[key].interrupted).toBe(false);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(runRouting.get("stop-retry-run")).toBe(key);

    vi.mocked(ipc.interruptSession).mockReset();
    vi.mocked(ipc.interruptSession).mockResolvedValue(true);
    await useChatStore.getState().interrupt(tab);
    expect(useChatStore.getState().bySession[key].interrupted).toBe(true);
    expect(useChatStore.getState().streamingByKey[key]).toBeUndefined();
    expect(runRouting.has("stop-retry-run")).toBe(false);
  });

  it.each(["keyboard", "button"])("handles a failed %s Stop with a visible, retryable error", async entry => {
    const tab = { engine: "omp", sessionId: "ui-stop", workspacePath: WS };
    const key = "omp/ui-stop";
    useChatStore.setState({ active: tab, openTabs: [tab] });
    const get = useChatStore.getState;
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "ui-run", sessionId: tab.sessionId });
    await get().send("working", []);
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false).mockResolvedValueOnce(false);
    const stop = () => interruptFromUi(entry === "button" ? tab : undefined);
    await expect(stop()).resolves.toBeUndefined();
    expect(get().bySession[key]).toMatchObject({ streaming: true, error: i18n.t("chat.stopFailed") });
    expect(runRouting.get("ui-run")).toBe(key);
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(true).mockResolvedValueOnce(true);
    await stop();
    expect(get().bySession[key]).toMatchObject({ streaming: false, error: null });
    expect(runRouting.has("ui-run")).toBe(false);
  });

  it.each(["done", "error"] as const)("keeps an observer's queue parked on %s after a failed Stop", async kind => {
    const tab = { engine: "omp", sessionId: "observed-stop", workspacePath: WS };
    const key = "omp/observed-stop";
    const runId = "observed-" + kind;
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
    const get = useChatStore.getState;
    const deps = { ...engineDeps(), drainQueue: vi.fn() };
    handleEngineEvents([{ ...tab, runId, seq: 1, kind: "delta", data: "working" }], deps);
    expect(runRouting.get(runId)).toBe(key);
    expect(get().bySession[key].observedTurn).toBeDefined();
    get().queueMessage("wait for me", []);
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false).mockResolvedValueOnce(false);
    await expect(get().interrupt()).rejects.toThrow("run_stop_failed");
    expect(get().bySession[key].error).toBe(i18n.t("chat.stopFailed"));
    handleEngineEvents([{ ...tab, runId, seq: 2, kind, data: kind === "done" ? {} : "stopped" }], deps);
    expect(deps.drainQueue).not.toHaveBeenCalled();
    expect(get().bySession[key]).toMatchObject({ streaming: false, interrupted: true, error: null });
    expect(get().bySession[key].queue).toHaveLength(1);
    expect(get().streamingByKey[key]).toBeUndefined();
    expect(runRouting.has(runId)).toBe(false);
  });

  it("does not retry a confirmed stop when the receipt echoes the same run", async () => {
    const tab = { engine: "omp", sessionId: "confirmed", workspacePath: WS };
    const key = "omp/confirmed";
    useChatStore.setState({ active: tab, openTabs: [tab] });
    const get = useChatStore.getState;
    const receipt = Promise.withResolvers<SendResult>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(receipt.promise);
    const sending = get().send("stop once", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
    const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    await get().interrupt();
    receipt.resolve({ runId, sessionId: tab.sessionId });
    expect(await sending).toBe(false);
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([[tab.sessionId], [runId]]);
    expect(settledRuns.has(runId)).toBe(true);
    expect(runRouting.has(runId)).toBe(false);
    expect(get().bySession[key]).toMatchObject({ streaming: false, interrupted: true, error: null });
  });

  it.each(["accepted", "false", "rejected", "done before receipt", "done during retry", "done after failure"])(
    "keeps the acknowledged run stoppable after two failed initial stops (%s)", async outcome => {
      const tab = { engine: "omp", sessionId: "late", workspacePath: WS };
      const key = "omp/late";
      useChatStore.setState({ active: tab, openTabs: [tab] });
      const get = useChatStore.getState;
      const receipt = Promise.withResolvers<SendResult>();
      const retry = Promise.withResolvers<boolean>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(receipt.promise);
      vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false).mockRejectedValueOnce(Error("offline"));
      const sending = get().send("hello", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
      const requested = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
      const runId = outcome === "done before receipt" ? requested : "acknowledged";
      const drainQueue = vi.fn();
      const done = () => handleEngineEvents([{
        ...tab, runId, seq: 1, kind: "done", data: {},
      }], { ...engineDeps(), drainQueue });
      await expect(get().interrupt()).rejects.toThrow("run_stop_failed");
      expect(get().bySession[key].error).toBe(i18n.t("chat.stopFailed"));
      expect(runRouting.get(requested)).toBe(key);
      expect(get().streamingByKey[key]).toBe(true);
      if (outcome === "done before receipt") done();
      else vi.mocked(ipc.interruptSession).mockReturnValueOnce(retry.promise);
      receipt.resolve({ runId, sessionId: tab.sessionId });
      if (outcome !== "done before receipt") {
        await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledTimes(3));
        expect(ipc.interruptSession).toHaveBeenLastCalledWith(runId);
        expect(runRouting.get(runId)).toBe(key);
        expect(settledRuns.has(runId)).toBe(false);
        expect(hasUnackedSend(key)).toBe(true);
        if (outcome === "done during retry") done();
        if (outcome === "rejected") retry.reject(Error("offline"));
        else retry.resolve(outcome === "accepted");
      }
      expect(await sending).toBe(false);
      expect(hasUnackedSend(key)).toBe(false);
      if (outcome === "done after failure") {
        get().setSessionError(key, "newer warning");
        done();
      }
      if (outcome === "done before receipt") expect(ipc.interruptSession).toHaveBeenCalledTimes(2);
      if (outcome === "false" || outcome === "rejected") {
        expect(get().bySession[key]).toMatchObject({ streaming: true, error: i18n.t("chat.stopFailed") });
        expect(get().streamingByKey[key]).toBe(true);
        expect(runRouting.get(runId)).toBe(key);
        expect(settledRuns.has(runId)).toBe(false);
        await get().interrupt();
      }
      const settled = get().bySession[key];
      expect(settled).toMatchObject({
        streaming: false, interrupted: true, turnStartedAt: null, retry: null,
        error: outcome === "done after failure" ? "newer warning" : null,
      });
      expect(drainQueue).not.toHaveBeenCalled();
      expect(get().streamingByKey[key]).toBeUndefined();
      expect(runRouting.size).toBe(0);
      done();
      done();
      expect(get().bySession[key]).toBe(settled);
    },
  );

  it("accepts a matching done after run Stop returns false while native Stop is still pending", async () => {
    const tab = { engine: "omp", sessionId: "slow-native", workspacePath: WS };
    const key = "omp/slow-native";
    useChatStore.setState({ active: tab, openTabs: [tab] });
    const get = useChatStore.getState;
    const runId = "slow-native-run";
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: tab.sessionId });
    await get().send("first", []);
    const native = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(native.promise).mockResolvedValueOnce(false);
    const stopping = get().interrupt();
    await new Promise(resolve => setTimeout(resolve, 0));
    handleEngineEvents([{ ...tab, runId, seq: 1, kind: "done", data: {} }], engineDeps());
    native.resolve(false);
    await stopping;
    expect(get().bySession[key]).toMatchObject({ streaming: false, interrupted: true, error: null });
    expect(get().streamingByKey[key]).toBeUndefined();
    expect(runRouting.has(runId)).toBe(false);
  });

  it("surfaces a rejected run stop even when the session stop was accepted", async () => {
    const tab = { engine: "omp", sessionId: "partial-stop-session", workspacePath: WS };
    const key = "omp/partial-stop-session";
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [tab],
      active: tab,
      bySession: { [key]: { ...EMPTY_SESSION, streaming: true, interrupted: false } },
      streamingByKey: { [key]: true },
    });
    runRouting.set("accepted-stop-run", key);
    runRouting.set("rejected-stop-run", key);
    vi.mocked(ipc.interruptSession).mockImplementation(async (id) => {
      if (id === tab.sessionId || id === "accepted-stop-run") return true;
      return false;
    });

    await expect(useChatStore.getState().interrupt(tab)).rejects.toThrow("run_stop_failed");

    expect(runRouting.has("accepted-stop-run")).toBe(false);
    expect(runRouting.get("rejected-stop-run")).toBe(key);
    expect(useChatStore.getState().bySession[key].interrupted).toBe(false);
    expect(useChatStore.getState().bySession[key].streaming).toBe(true);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
  });

  it("does not launch a stopped before-turn generation after a replacement starts", async () => {
    const tab = { engine: "omp", sessionId: "preparing-42", workspacePath: WS };
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });
    const preparation = Promise.withResolvers<void>();
    const beforeTurns: string[] = [];
    const started: string[] = [];
    const finished: string[] = [];
    const dispose = registerTurnHooks("test.stop-preparation", {
      beforeTurn: (event) => {
        beforeTurns.push(event.turnId);
        if (beforeTurns.length === 1) return preparation.promise;
      },
      onTurnStarted: (event) => { started.push(event.turnId); },
      afterTurn: (event) => { finished.push(event.turnId); },
    });
    const first = useChatStore.getState().send("stopped", []);
    try {
      await vi.waitFor(() => expect(beforeTurns).toHaveLength(1));
      await useChatStore.getState().interrupt();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(started).toEqual([]);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "run-replacement", sessionId: "preparing-42" });
      await useChatStore.getState().send("replacement", []);
      preparation.resolve();
      await first;
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(started).toEqual([beforeTurns[1]]);
      handleEngineEvents([
        { runId: "run-replacement", sessionId: "preparing-42", engine: "omp", seq: 1, kind: "done", data: { usage: null } },
      ], engineDeps());
      await Promise.resolve();
      expect(finished).toEqual(started);
    } finally {
      preparation.resolve();
      await first;
      dispose();
    }
  });

  it("cancels only the old run when its acknowledgement follows a replacement launch", async () => {
    const tab = { engine: "omp", sessionId: "overlap-session", workspacePath: WS };
    const key = "omp/overlap-session";
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });
    const oldLaunch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(oldLaunch.promise);
    const started: string[] = [];
    const finished: Array<{ turnId: string; status: string }> = [];
    const dispose = registerTurnHooks("test.overlapping-launches", {
      onTurnStarted: (event) => { started.push(event.turnId); },
      afterTurn: (event) => { finished.push({ turnId: event.turnId, status: event.status }); },
    });
    const oldSending = useChatStore.getState().send("first", []);
    try {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      await useChatStore.getState().interrupt();
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "run-overlap-b", sessionId: tab.sessionId });
      await useChatStore.getState().send("replacement", []);
      const replacementTurnId = started[1];
      vi.mocked(ipc.interruptSession).mockClear();
      oldLaunch.resolve({ runId: "run-overlap-a", sessionId: tab.sessionId });
      await oldSending;
      expect(ipc.interruptSession).toHaveBeenCalledWith("run-overlap-a");
      expect(ipc.interruptSession).not.toHaveBeenCalledWith(tab.sessionId);
      expect(ipc.interruptSession).not.toHaveBeenCalledWith("run-overlap-b");
      expect(useChatStore.getState().streamingByKey[key]).toBe(true);
      expect(finished).toEqual([{ turnId: started[0], status: "cancelled" }]);
      handleEngineEvents([
        { runId: "run-overlap-b", sessionId: tab.sessionId, engine: "omp", seq: 1, kind: "done", data: { usage: null } },
      ], engineDeps());
      await Promise.resolve();
      expect(finished).toEqual([
        { turnId: started[0], status: "cancelled" },
        { turnId: replacementTurnId, status: "completed" },
      ]);
    } finally {
      oldLaunch.resolve({ runId: "run-overlap-a", sessionId: tab.sessionId });
      await oldSending;
      dispose();
    }
  });
});
describe("image validation before delivery", () => {
  const tab = { engine: "omp", sessionId: null, workspacePath: WS };
  const key = sessionKey(tab.engine, null, WS);
  const get = useChatStore.getState;
  const unavailable = "ccgui-image:unavailable";
  beforeEach(() => {
    resetStore();
    useChatStore.setState({
      active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, rewindAttachments: true, continuation: "prior summary" } },
    });
  });

  it.each(["session image is unavailable", "send_images_too_large", "CCGUI_FOLLOWUP_DELIVERY_UNKNOWN"])(
    "pauses dependent messages without losing newer input (%s)", async failure => {
      const receipt = Promise.withResolvers<SendResult>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(receipt.promise);
      const sending = get().send("edit", [unavailable]);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
      get().queueMessage("照上面做", []);
      get().setDraft(key, "new input");
      get().setComposerAttachments(key, { ...EMPTY_ATTACHMENTS, images: ["new.png"] });
      receipt.reject(Error(failure));
      expect(await sending).toBe(false);
      await new Promise(resolve => setTimeout(resolve, 0));
      expect(ipc.sendMessage).toHaveBeenCalledOnce();
      const session = get().bySession[key];
      expect(session).toMatchObject({ streaming: false, rewindAttachments: true, continuation: "prior summary" });
      expect(session.queue.map(row => row.text)).toEqual(["照上面做"]);
      if (failure === "CCGUI_FOLLOWUP_DELIVERY_UNKNOWN") {
        expect(session.deliveryUncertain).toBe(true);
        expect(session.messages.map(row => row.text)).toEqual(["edit"]);
        expect(get().drafts[key]).toBe("new input");
        expect(get().composerAttachments[key].images).toEqual(["new.png"]);
        return;
      }
      expect(session.messages).toEqual([]);
      expect(session.error).toBe(i18n.t(failure === "send_images_too_large" ? "chat.sendImagesTooLarge" : "chat.sendImageUnavailable"));
      expect(get().drafts[key]).toBe("edit\nnew input");
      expect(get().composerAttachments[key].images).toEqual([unavailable, "new.png"]);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "retry", sessionId: "sent" });
      expect(await get().send("corrected", ["new.png"])).toBe(true);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
      expect(vi.mocked(ipc.sendMessage).mock.calls[1][0].promptContributions)
        .toContainEqual(expect.objectContaining({ content: "prior summary" }));
      expect(get().bySession["omp/sent"].continuation).toBeUndefined();
    },
  );

  it("restores a definite rejection even after an unconfirmed Stop", async () => {
    const receipt = Promise.withResolvers<SendResult>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(receipt.promise);
    const sending = get().send("edit", [unavailable]);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
    get().queueMessage("dependent", []);
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false);
    await expect(get().interrupt()).rejects.toThrow("run_stop_failed");
    receipt.reject(Error("session image is unavailable"));
    expect(await sending).toBe(false);
    expect(get().bySession[key]).toMatchObject({
      streaming: false, error: i18n.t("chat.sendImageUnavailable"), messages: [],
      continuation: "prior summary", queue: [{ text: "dependent" }],
    });
    expect(get().streamingByKey[key]).toBeUndefined();
    expect(get().drafts[key]).toBe("edit");
    expect(get().composerAttachments[key].images).toEqual([unavailable]);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(hasUnackedSend(key)).toBe(false);
    expect(runRouting.size).toBe(0);
  });

  it("returns the original unavailable queue head to its own queue until an explicit retry", async () => {
    get().queueMessage("first", [unavailable]);
    get().queueMessage("later", []);
    get().setDraft(key, "other input");
    const [head, tail] = get().bySession[key].queue;
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce("session image is unavailable");
    expect(await get().sendQueuedNow(head.id, key)).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(get().bySession[key].queue[0]).toBe(head);
    expect(get().bySession[key].queue[1]).toBe(tail);
    expect(get().drafts[key]).toBe("other input");
    expect(get().bySession[key].messages).toEqual([]);
    expect(get().bySession[key].continuation).toBe("prior summary");
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "retry", sessionId: "sent" });
    expect(await get().sendQueuedNow(head.id, key)).toBe(true);
    expect(get().bySession["omp/sent"].queue).toEqual([tail]);
  });

  it("still sends an ordinary 512 KiB message intact", async () => {
    useChatStore.setState({ bySession: { [key]: EMPTY_SESSION } });
    const text = "x".repeat(512 * 1024);
    expect(await get().send(text, [])).toBe(true);
    expect(vi.mocked(ipc.sendMessage).mock.calls[0][0].prompt === text).toBe(true);
  });
});

describe("Claude parked send ownership", () => {
  const tab = { engine: "claude", sessionId: "ownership", workspacePath: WS };
  const key = "claude/ownership";
  const get = useChatStore.getState;
  beforeEach(() => {
    resetStore();
    useChatStore.setState({ active: tab, openTabs: [tab], composerAttachments: {},
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
  });

  it.each([true, false])("resends only the original computer-use grant (%s)", async original => {
    const guard = vi.spyOn(await import("./computer-use"), "computerUseRefusalKey").mockReturnValue(null);
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
        handleEngineEvents([{ ...tab, runId: runId!, kind: "done", seq: 1, data: {} }], engineDeps());
        return { runId: runId!, sessionId: tab.sessionId };
      }).mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
      await get().send("original", [], { computerUse: original });
      await get().send("withdrawn", [], { computerUse: !original });
      await get().resendLastUser(key);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: "original", computerUse: original }));
    } finally {
      guard.mockRestore();
    }
  });

  it.each(["CCGUI_FOLLOWUP_CHANGED", "invalid image"])("restores the rejected send before releasing the queue (%s)", async failure => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const e = { ...tab, runId: "parked-owner" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().setDraft(key, "new");
      get().queueMessage("queued", [], undefined, tab);
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }]);
      throw Error(failure);
    }).mockImplementationOnce(async ({runId}) => ({runId: runId!, sessionId: tab.sessionId}));
    await get().send("unsent", ["old.png"]);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background", "queued"]);
    expect(get().drafts[key]).toBe("unsent\nnew");
    expect(get().composerAttachments[key].images).toEqual(["old.png"]);
    expect(get().bySession[key].streaming).toBe(true);
  });

  it("restores a late rejection without disturbing a replacement send", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().setDraft(key, "new");
      await get().send("replacement", []);
      throw Error("invalid image");
    }).mockImplementationOnce(async ({ runId }) => ({ runId: runId!, sessionId: tab.sessionId }));
    await get().send("unsent", ["old.png"]);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["replacement"]);
    expect(get().drafts[key]).toBe("unsent\nnew");
    expect(get().composerAttachments[key].images).toEqual(["old.png"]);
    expect(get().bySession[key].streaming).toBe(true);
  });

  it.each(["success", "stop"])("holds the queue across the old done and the new launch (%s)", async outcome => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const old = { ...tab, runId: "parked-owner" };
    const ack = Promise.withResolvers<void>();
    const ready = Promise.withResolvers<void>();
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      get().queueMessage("queued", [], undefined, tab);
      emit([{ ...old, seq: 2, kind: "turn_resumed", data: null },
        { ...old, seq: 3, kind: "delta", data: "background" },
        { ...old, seq: 4, kind: "done", data: {} }]);
      ready.resolve();
      await ack.promise;
      return { runId: runId!, sessionId: tab.sessionId };
    });
    const send = get().send("interject", []);
    await ready.promise;
    const next = { ...tab, runId: vi.mocked(ipc.sendMessage).mock.calls[0][0].runId! };
    try {
      expect(get().bySession[key].streaming).toBe(true);
      expect(get().streamingByKey[key]).toBe(true);
      expect(get().bySession[key].queue.map(item => item.text)).toEqual(["queued"]);
      emit([{ ...next, seq: 1, kind: "launch", data: { model: "claude" } }]);
      if (outcome === "stop") await get().interrupt();
    } finally {
      ack.resolve();
      await send;
    }
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    emit([{ ...next, seq: 2, kind: "delta", data: "new answer" },
      { ...next, seq: 3, kind: "done", data: {} }]);
    if (outcome === "stop") {
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(get().bySession[key].queue.map(item => item.text)).toEqual(["queued"]);
    } else {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
      expect(get().bySession[key].messages.slice(-2).map(m => m.text)).toEqual(["new answer", "queued"]);
    }
  });

  it("restores missing images even when the old reply has already finished", async () => {
    const e = { ...tab, runId: "parked-owner" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }], engineDeps());
      throw Error("image not found");
    });
    await get().send("unsent", ["missing.png"]);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background"]);
    expect(get().drafts[key]).toBe("unsent");
    expect(get().composerAttachments[key].images).toEqual(["missing.png"]);
    expect(get().bySession[key].streaming).toBe(false);
  });

  it.each([true, false])("keeps uncertain delivery visible without retrying (old error first %s)", async early => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const e = { ...tab, runId: "parked-owner" };
    const failOld = () => emit([{ ...e, seq: 4, kind: "error", data: "old failed" }]);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().queueMessage("later", [], undefined, tab);
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" }]);
      if (early) failOld();
      throw Error("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
    });
    await get().send("possibly sent", []);
    if (!early) failOld();
    emit([{ ...e, seq: 5, kind: "warn", data: "late stderr" }]);
    const session = get().bySession[key];
    expect(session.error).toBe(i18n.t("chat.followupDeliveryUnknown"));
    expect(session.messages.map(m => m.text)).toContain("possibly sent");
    expect(get().drafts[key]).toBeFalsy();
    expect(session.queue.map(item => item.text)).toEqual(["later"]);
    expect(session.streaming).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  });

  it("replays a foreign provisional done, resumption and answer in order", async () => {
    const e = { ...tab, runId: "other-auto" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
        { ...e, seq: 2, kind: "delta", data: "first" },
        { ...e, seq: 3, kind: "done", data: { awaitingFollowup: true } }], engineDeps());
      handleEngineEvents([{ ...e, seq: 4, kind: "turn_resumed", data: null },
        { ...e, seq: 5, kind: "delta", data: "last" },
        { ...e, seq: 6, kind: "done", data: {} }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["first", "last"]);
    expect(get().bySession[key].streaming).toBe(false);
  });

  it("routes an unidentified prefix once a different session is known", async () => {
    const e = { ...tab, sessionId: "other-session", runId: "other-prefix" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, sessionId: null, seq: 1, kind: "delta", data: "prefix" },
        { ...e, seq: 2, kind: "done", data: {} }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession["claude/other-session"].messages.map(m => m.text)).toEqual(["prefix"]);
  });

  it("does not drain between a buffered provisional done and its resumption", async () => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
    const e = { ...tab, runId: "remote-resuming" };
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().queueMessage("later", [], undefined, tab);
      emit([{ ...e, seq: 1, kind: "delta", data: "first" },
        { ...e, seq: 2, kind: "done", data: { awaitingFollowup: true } },
        { ...e, seq: 3, kind: "turn_resumed", data: null },
        { ...e, seq: 4, kind: "delta", data: "final" }]);
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession[key].queue.map(item => item.text)).toEqual(["later"]);
    emit([{ ...e, seq: 5, kind: "done", data: {} }]);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["first", "final", "later"]);
  });

  it("replays foreign question and plan settlements after the cards", async () => {
    const e = { ...tab, runId: "other-approval" };
    const plan = { ...e, planId: "p", revision: 1, title: "Plan", content: "Steps", status: "awaiting_review" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
        { ...e, seq: 2, kind: "question", data: { requestId: "r", permission: { toolName: "Read", input: {} } } },
        { ...e, seq: 3, kind: "question_settled", data: { requestId: "r", decision: "deny" } },
        { ...e, seq: 4, kind: "plan_review", data: plan },
        { ...e, seq: 5, kind: "done", data: {} },
        { ...e, seq: 6, kind: "plan_review_settled", data: { ...plan, status: "expired" } }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    const rows = get().bySession[key].messages;
    expect(rows.find(m => m.question)?.question?.status).toBe("dismissed");
    expect(rows.find(m => m.planReview)?.planReview?.status).toBe("expired");
  });

  it("replays a legacy backend's early answer after its ACK confirms ownership", async () => {
    const finished = vi.fn();
    const dispose = registerTurnHooks("test.legacy-owner", { afterTurn: finished });
    const e = { ...tab, runId: "legacy-owner" };
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        handleEngineEvents([
          ...Array.from({ length: 300 }, (_, seq) => ({ ...e, seq, kind: "delta" as const, data: "字" })),
          { ...e, seq: 300, kind: "done", data: {} },
        ], engineDeps());
        expect(finished).not.toHaveBeenCalled();
        return { runId: e.runId, sessionId: e.sessionId };
      });
      await get().send("local", []);
      await vi.waitFor(() => expect(finished).toHaveBeenCalledTimes(1));
      expect(finished.mock.calls[0][0]).toMatchObject({ status: "completed", runId: e.runId });
      expect(get().bySession[key].messages.map(m => m.text)).toEqual(["local", "字".repeat(300)]);
    } finally {
      dispose();
    }
  });

  it.each(["beforeSwitch", "beforeTurn"])("withdraws a send replaced during %s without losing its draft", async hook => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const gate = Promise.withResolvers<void>();
    const entered = Promise.withResolvers<void>();
    const pause = () => { entered.resolve(); return gate.promise; };
    if (hook === "beforeSwitch") {
      useChatStore.setState({ pendingRuntimeSwitch: {
        sourceEngine: "codex", sourceSessionId: "source", targetEngine: tab.engine,
        targetSessionId: tab.sessionId, workspacePath: tab.workspacePath,
      } });
    }
    const dispose = hook === "beforeSwitch"
      ? registerRuntimeSwitchHooks("test.prepare-queue", { beforeSwitch: pause })
      : registerTurnHooks("test.prepare-queue", { beforeTurn: pause });
    try {
      const first = get().send("unsent", ["lost.png"]);
      await entered.promise;
      get().queueMessage("queued", [], undefined, tab);
      const e = { ...tab, runId: "parked-owner" };
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }]);
      gate.resolve();
      await first;
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background", "queued"]);
      expect(get().drafts[key]).toBe("unsent");
      expect(get().composerAttachments[key].images).toEqual(["lost.png"]);
    } finally {
      gate.resolve();
      dispose();
    }
  });

  it("keeps an automatically resumed run alive after an image error", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      const e = { ...tab, runId: "parked-owner" };
      handleEngineEvents([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" }], engineDeps());
      throw Error("image not found");
    });
    await get().send("rejected", ["missing.png"]);
    expect(get().bySession[key].streaming).toBe(true);
    expect(get().streamingByKey[key]).toBe(true);
    expect(get().drafts[key]).toBe("rejected");
    handleEngineEvents([{ ...tab, runId: "parked-owner", seq: 3, kind: "done", data: {} }], engineDeps());
  });

  it("settles an oversized early answer and marks the local history for recovery", async () => {
    const e = { ...tab, runId: "large-legacy" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...e, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
        { ...e, seq: 1, kind: "done", data: {} },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    expect(get().bySession[key].streaming).toBe(false);
    expect(get().bySession[key].historyEvicted).toBe(true);
  });

  it.each(["before", "after", "queued"])("recovers oversized early replies on error (%s ACK / successor)", async timing => {
    const event = { ...tab, runId: "large-error-" + timing };
    const failure = { ...event, seq: 1, kind: "error" as const, data: "disconnected" };
    const meta = { ...tab, title: "existing", updatedAt: 1, messageCount: 1 };
    useChatStore.setState({ sessions: [meta] as SessionMeta[] });
    const page = vi.mocked(ipc.loadSessionPage);
    const reloads = () => page.mock.calls.filter(call => call[4] === true);
    page.mockClear().mockResolvedValue({
      messages: [{ seq: 1, role: "assistant", text: "补回的回答🙂", ts: null }],
      nextBefore: null, subagentHistory: [],
    });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...event, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
        ...(timing === "before" ? [failure] : []),
      ], engineDeps());
      return { runId: event.runId, sessionId: event.sessionId };
    });
    await get().send("local", []);
    if (timing !== "before") {
      expect(get().bySession[key].historyEvicted).toBe(true);
      expect(reloads()).toHaveLength(0);
      const deps = engineDeps();
      if (timing === "queued") {
        deps.drainQueue = () => {
          routeRun("queued-recovery", key);
          useChatStore.setState(s => ({
            streamingByKey: { [key]: true },
            bySession: { [key]: { ...s.bySession[key], streaming: true } },
          }));
        };
      }
      handleEngineEvents([failure, failure], deps);
      if (timing === "queued") {
        await Promise.resolve();
        expect(reloads()).toHaveLength(0);
        handleEngineEvents([{ ...event, runId: "queued-recovery", seq: 2, kind: "done", data: {} }], engineDeps());
      }
    }
    await vi.waitFor(() => expect(get().bySession[key].historyEvicted).toBe(false));
    expect(reloads()).toHaveLength(1);
    expect(get().bySession[key].messages.at(-1)?.text).toBe("补回的回答🙂");
    if (timing !== "queued") expect(get().bySession[key].error).toBe("disconnected");
  });

  it("reloads history after done when oversized early events arrived before ACK", async () => {
    const e = { ...tab, runId: "large-still-streaming" };
    const meta: SessionMeta = {
      ...tab, title: "t", filePath: "/ws/ownership", fileSize: 10, fileMtimeMs: 1,
      preview: "", createdAt: 1, updatedAt: 1, messageCount: 1, pinned: false, customTitle: null,
    };
    const originalReload = get().reloadSession;
    const reloadSession = vi.fn().mockResolvedValue(undefined);
    useChatStore.setState({ sessions: [meta], reloadSession });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...e, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    await Promise.resolve();
    expect(get().bySession[key].streaming).toBe(true);
    expect(get().bySession[key].historyEvicted).toBe(true);
    expect(reloadSession).not.toHaveBeenCalled();

    handleEngineEvents([{ ...e, seq: 1, kind: "done", data: {} }], engineDeps());
    await Promise.resolve();
    expect(get().bySession[key].streaming).toBe(false);
    expect(reloadSession).toHaveBeenCalledTimes(1);
    expect(reloadSession).toHaveBeenCalledWith(meta);
    useChatStore.setState({ reloadSession: originalReload });
  });

  it("preserves alternating early thinking and text beyond the old event cap", async () => {
    const e = { ...tab, runId: "mixed-legacy" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        ...Array.from({ length: 300 }, (_, seq) => ({ ...e, seq,
          kind: seq % 2 ? "thinking" as const : "delta" as const, data: String(seq) + "|" })),
        { ...e, seq: 300, kind: "done", data: {} },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    const rows = get().bySession[key].messages.slice(1);
    for (const [offset, role] of ["assistant", "thinking"].entries()) {
      expect(rows.filter(m => m.role === role).map(m => m.text).join("")).toBe(
        Array.from({ length: 150 }, (_, i) => (2 * i + offset) + "|").join(""),
      );
    }
    expect(get().bySession[key].streaming).toBe(false);
  });

  it("does not give a foreign turn the local afterTurn hook", async () => {
    const finished = vi.fn();
    const dispose = registerTurnHooks("test.foreign", { afterTurn: finished });
    const e = { ...tab, runId: "foreign-owner" };
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
          { ...e, seq: 2, kind: "delta", data: "remote" }], engineDeps());
        throw Error("CCGUI_FOLLOWUP_CHANGED");
      });
      await get().send("local", []);
      handleEngineEvents([{ ...e, seq: 3, kind: "done", data: {} }], engineDeps());
      await vi.waitFor(() => expect(finished).toHaveBeenCalledTimes(1));
      expect(finished.mock.calls[0][0].status).toBe("failed");
      expect(get().bySession[key].messages.map(m => m.text)).toContain("remote");
    } finally {
      dispose();
    }
  });

  it("send inherits remote historySource from catalog when bySession has no prior source", async () => {
    const remoteMeta: SessionMeta = {
      engine: "codex",
      sessionId: "remote-send-1",
      workspacePath: WS,
      filePath: "",
      fileSize: 0,
      fileMtimeMs: 0,
      title: "remote",
      preview: "",
      createdAt: null,
      updatedAt: null,
      messageCount: 1,
      pinned: false,
      customTitle: null,
      remote: true,
      remotePath: "/home/u/.codex/sessions/remote-send-1.jsonl",
    };
    const remoteTab = { engine: "codex", sessionId: "remote-send-1", workspacePath: WS };
    useChatStore.setState({
      sessions: [remoteMeta],
      active: remoteTab,
      openTabs: [remoteTab],
      bySession: {},
    });
    await useChatStore.getState().send("hello remote", []);
    expect(useChatStore.getState().bySession["codex/remote-send-1"]?.historySource).toEqual({
      workspacePath: WS,
      remote: true,
      remotePath: remoteMeta.remotePath,
      filePath: "",
    });

    const oldPath = remoteMeta.remotePath;
    const updated = { ...remoteMeta, remotePath: "/home/u/.codex/sessions/new.jsonl" };
    useChatStore.setState({
      sessions: [updated], streamingByKey: {},
      bySession: { "codex/remote-send-1": {
        ...useChatStore.getState().bySession["codex/remote-send-1"], streaming: false,
      } },
    });
    await useChatStore.getState().send("new question", []);
    const changed = useChatStore.getState().bySession["codex/remote-send-1"];
    expect(changed.messages.map((m) => m.text)).toEqual(["new question"]);
    expect(changed.historySource?.remotePath).not.toBe(oldPath);
    expect(changed.historySource?.remotePath).toBe(updated.remotePath);

    // When a stale historySource from another workspace (or missing remote info)
    // is already cached under the shared sessionKey, send refreshes it from the
    // matching catalog entry rather than keeping the wrong workspace/source.
    useChatStore.setState({
      sessions: [remoteMeta],
      active: remoteTab,
      openTabs: [remoteTab],
      bySession: {
        "codex/remote-send-1": {
          ...useChatStore.getState().bySession["codex/remote-send-1"],
          streaming: false,
          historySource: { workspacePath: "/other/ws", remote: false, filePath: "/other/ws/stale.jsonl" },
        },
      },
      streamingByKey: {},
    });
    await useChatStore.getState().send("hello again", []);
    expect(useChatStore.getState().bySession["codex/remote-send-1"]?.historySource).toEqual({
      workspacePath: WS,
      remote: true,
      remotePath: remoteMeta.remotePath,
      filePath: "",
    });
  });
});

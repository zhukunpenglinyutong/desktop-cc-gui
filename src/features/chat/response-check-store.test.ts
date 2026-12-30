import "./chat-ipc-test-fixture";
import { deps, resetTurn } from "./chat-turn-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useChatStore } from "./store";
import { handleEngineEvents, migrateRunOutput } from "./store/engine-events";
import { beginRunPhase, dropStreamDisplayContext, readRunDisplay } from "./store/engine-display";
import { buildRows } from "./components/timeline-rows";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION, flushPendingStreams, retireRunRoute, routeRun } from "./store/stream";

// Keep the real timeline role constants while isolating terminal IPC.
vi.mock("@/lib/ipc", async importOriginal => ({
  ...await importOriginal<typeof import("@/lib/ipc")>(),
  ipc: { rescanSessions: vi.fn(async () => {}) },
}));

const KEY = sessionKey("omp", "s-1", "/tmp/ws");
let runId = "response-check-run-0";
let runCounter = 0;

function ev(
  kind: "launch" | "served" | "model" | "effort" | "done" | "delta" | "message" | "usage" | "turn_resumed",
  seq: number,
  data: unknown,
) {
  return { runId, sessionId: "s-1", engine: "omp", seq, kind, data };
}

const session = () => useChatStore.getState().bySession[KEY]!;

describe("the response check's engine wiring", () => {
  beforeEach(() => {
    runId = `response-check-run-${++runCounter}`;
    resetTurn({
      bySession: { [KEY]: { ...EMPTY_SESSION } },
    });
  });

  it.each([true, false])("settles each owner's launch, served check and selection (tool-only B: %s)", toolOnly => {
    const other = `${runId}-B`;
    const launchA = { model: "provider/model-A", effort: "low" };
    const launchB = { model: "provider/model-B", effort: "high" };
    handleEngineEvents([
      ev("launch", 1, { ...launchA, reportsServed: true }),
      ev("delta", 2, "**你好"),
      { ...ev("launch", 1, launchB), runId: other },
      { ...ev("served", 2, { model: "served-B", effort: "high" }), runId: other },
      { ...ev("message", 3, toolOnly ? { role: "tool", text: "Read" } : { role: "assistant", text: "answer B" }), runId: other },
      ev("served", 3, { model: "served-A" }),
      ev("served", 4, { effort: "low" }),
      ev("delta", 5, "🙂**"),
      ev("done", 6, {}),
    ], deps());
    const a = session().messages[0];
    expect(a).toMatchObject({
      ...launchA, text: "**你好🙂**", live: false,
      responseCheck: { requested: launchA, served: { model: "served-A", effort: "low" }, reportsServed: true },
    });
    expect(readRunDisplay(runId)).toBeUndefined();
    expect(readRunDisplay(other)).toMatchObject(launchB);
    expect(session()).toMatchObject({
      activeModel: launchB.model, activeEffort: "high",
      responseCheck: { requested: launchB, served: { model: "served-B", effort: "high" } },
    });
    handleEngineEvents([{ ...ev("done", 4, {}), runId: other }], deps());
    expect(session().messages[0]).toBe(a);
    expect(session().messages).toHaveLength(2);
    if (toolOnly) expect(session().messages[1]).toMatchObject({ role: "tool", runId: other });
    else expect(session().messages[1]).toMatchObject({
      ...launchB, text: "answer B",
      responseCheck: { requested: launchB, served: { model: "served-B", effort: "high" } },
    });
    expect(readRunDisplay(other)).toBeUndefined();
  });

  it("updates only the reporting owner's pending and already flushed rows", () => {
    const other = `${runId}-other`;
    handleEngineEvents([
      ev("launch", 1, { model: "old", effort: "low" }),
      ev("delta", 2, "A"),
      { ...ev("launch", 1, { model: "sibling", effort: "high" }), runId: other },
      { ...ev("delta", 2, "B"), runId: other },
      ev("model", 3, "changed"),
    ], deps());
    flushPendingStreams(deps().set);
    const sibling = session().messages[1];
    expect(session().messages[0]).toMatchObject({ model: "changed", effort: "low" });
    expect(sibling).toMatchObject({ model: "sibling", effort: "high" });
    handleEngineEvents([ev("effort", 4, "medium"), ev("model", 5, "last")], deps());
    expect(session().messages[0]).toMatchObject({ model: "last", effort: "medium" });
    expect(session().messages[1]).toBe(sibling);
    expect(session()).toMatchObject({ activeModel: "sibling", activeEffort: "high" });
    handleEngineEvents([ev("done", 6, {}), { ...ev("done", 3, {}), runId: other }], deps());
  });

  it.each(["delta", "message"] as const)("leaves a sibling's unreported selection absent starting with %s", kind => {
    const other = `${runId}-silent`;
    handleEngineEvents([
      ev("launch", 1, { model: "other", effort: "high" }),
      { ...ev(kind, 1, kind === "delta" ? "start " : { role: "assistant", text: "snapshot" }), runId: other },
      { ...ev("delta", 2, "answer"), runId: other },
    ], deps());
    expect(session().responseCheck).toBeNull();
    expect(readRunDisplay(runId)?.responseCheck?.requested.model).toBe("other");
    handleEngineEvents([
      { ...ev("done", 3, {}), runId: other },
      ev("done", 2, {}),
    ], deps());
    expect(session().messages.map(row => row.text)).toEqual(kind === "delta" ? ["start answer"] : ["snapshot", "answer"]);
    for (const row of session().messages) {
      expect(row.model).toBeUndefined();
      expect(row.effort).toBeUndefined();
      expect(row.responseCheck).toBeUndefined();
    }
  });

  it("stamps the visible body before a tool and a hidden dot, leaving an emoji-only resume independent", () => {
    handleEngineEvents([
      ev("launch", 1, { model: "first", effort: "low" }),
      ev("delta", 2, "正文"),
      ev("message", 3, { role: "tool", text: "Read" }),
      ev("delta", 4, "·"),
      { ...ev("usage", 5, { input_tokens: 100, output_tokens: 20 }), genMs: 200 },
      ev("done", 6, {}),
    ], deps());
    const body = session().messages[0];
    expect(body).toMatchObject({ text: "正文", generationMs: 200, usage: { output_tokens: 20 } });
    expect(session().messages[2].usage).toBeUndefined();
    expect(buildRows(session().messages)).toMatchObject([{ kind: "msg", turnFinal: true }, { kind: "process" }]);
    handleEngineEvents([
      ev("turn_resumed", 7, null),
      ev("launch", 8, { model: "second", effort: "high" }),
      ev("delta", 9, "🙂"),
    ], deps());
    const phase = readRunDisplay(runId)?.phase;
    expect(phase).toBeGreaterThan(0);
    handleEngineEvents([
      ev("turn_resumed", 10, null),
      ev("message", 11, { role: "tool", text: "Write" }),
      ev("done", 12, {}),
    ], deps());
    const rows = session().messages;
    expect(rows[0]).toBe(body);
    expect(rows[3]).toMatchObject({ text: "🙂", runPhase: phase, model: "second", effort: "high", live: false });
    expect(rows[4]).toMatchObject({ role: "tool", runPhase: phase });
    expect(buildRows(rows).flatMap(row => row.kind === "msg" && row.turnFinal ? [row.message.text] : []))
      .toEqual(["正文", "🙂"]);
  });

  it("moves a resumed phase with pending text and served evidence across a changed ACK", () => {
    const accepted = `${runId}-accepted`;
    const phase = beginRunPhase(runId, KEY, true);
    routeRun(runId, KEY);
    try {
      handleEngineEvents([
        ev("launch", 1, { model: "provider/model", effort: "low" }),
        ev("served", 2, { model: "actual" }),
        ev("delta", 3, "first"),
      ], deps());
      migrateRunOutput(runId, accepted, KEY, deps());
      retireRunRoute(runId);
      routeRun(accepted, KEY);
      expect(readRunDisplay(runId)).toBeUndefined();
      expect(readRunDisplay(accepted)).toMatchObject({ phase, model: "provider/model", effort: "low" });
      handleEngineEvents([
        { ...ev("delta", 4, " second"), runId: accepted },
        { ...ev("done", 5, {}), runId: accepted },
      ], deps());
      expect(session().messages).toMatchObject([{
        text: "first second", runId: accepted, runPhase: phase, live: false,
        responseCheck: { served: { model: "actual" } },
      }]);
      expect(readRunDisplay(accepted)).toBeUndefined();
    } finally {
      for (const id of [runId, accepted]) {
        retireRunRoute(id);
        dropStreamDisplayContext(id);
      }
    }
  });

  it("a launch opens the request side and seeds the display", () => {
    handleEngineEvents(
      [
        ev("launch", 1, {
          model: "百倍baibei/claude-opus-5-5",
          effort: "xhigh",
        }),
      ],
      deps(),
    );

    expect(session().responseCheck).toEqual({
      requested: { model: "百倍baibei/claude-opus-5-5", effort: "xhigh" },
      served: { model: null, effort: null },
    });
    expect(session().activeModel).toBe("百倍baibei/claude-opus-5-5");
    expect(session().activeEffort).toBe("xhigh");
  });

  it("preserves the adapter's resolved and explicitly unresolved model through settlement", () => {
    for (const comparisonModel of ["claude-opus-5-5", null]) {
      useChatStore.setState({
        bySession: {
          [KEY]: {
            ...EMPTY_SESSION,
            streaming: true,
            messages: [
              { seq: 1, role: "assistant", text: "ok", ts: null, live: true, runId },
            ],
          },
        },
      });
      handleEngineEvents(
        [ev("launch", 1, { model: "opus", comparisonModel, effort: "high" })],
        deps(),
      );
      handleEngineEvents(
        [ev("served", 2, { model: "claude-opus-5-5" })],
        deps(),
      );
      expect(session().responseCheck?.requested).toEqual({
        model: "opus",
        comparisonModel,
        effort: "high",
      });
      handleEngineEvents([ev("done", 3, { code: 0 })], deps());
      expect(
        session().messages.at(-1)?.responseCheck?.requested.comparisonModel,
      ).toBe(comparisonModel);
      runId = `response-check-run-${++runCounter}`;
    }
  });

  it("carries the engine's reportsServed flag through served reports and settlement", () => {
    useChatStore.setState({
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          streaming: true,
          messages: [{ seq: 1, role: "assistant", text: "ok", ts: null, live: true, runId }],
        },
      },
    });
    handleEngineEvents(
      [ev("launch", 1, { model: "deepseek-v4.1-flash", reportsServed: true })],
      deps(),
    );
    expect(session().responseCheck?.reportsServed).toBe(true);
    handleEngineEvents(
      [ev("served", 2, { model: "deepseek/deepseek-v4.1-flash-1017" })],
      deps(),
    );
    expect(session().responseCheck).toEqual({
      requested: { model: "deepseek-v4.1-flash", effort: null },
      served: { model: "deepseek/deepseek-v4.1-flash-1017", effort: null },
      reportsServed: true,
    });
    handleEngineEvents([ev("done", 3, {})], deps());
    const assistant = session().messages.find((m) => m.role === "assistant");
    expect(assistant?.responseCheck?.reportsServed).toBe(true);
  });

  it("only an explicit true marks a launch as able to report", () => {
    for (const reportsServed of [undefined, false, "true", 1]) {
      handleEngineEvents(
        [ev("launch", 1, { model: "kimi-k2", reportsServed })],
        deps(),
      );
      expect(session().responseCheck?.reportsServed).toBeUndefined();
    }
  });

  it("a served report fills only the response side", () => {
    handleEngineEvents(
      [ev("launch", 1, { model: "claude-opus-5-5", effort: "xhigh" })],
      deps(),
    );
    handleEngineEvents([ev("served", 2, { model: "gpt-5.6-luna" })], deps());

    expect(session().responseCheck).toEqual({
      requested: { model: "claude-opus-5-5", effort: "xhigh" },
      served: { model: "gpt-5.6-luna", effort: null },
    });
  });

  it("the next run's launch drops the previous response side", () => {
    handleEngineEvents(
      [ev("launch", 1, { model: "claude-opus-5-5", effort: "xhigh" })],
      deps(),
    );
    handleEngineEvents([ev("served", 2, { model: "claude-opus-5-5" })], deps());

    runId = `${runId}-next`;
    handleEngineEvents(
      [ev("launch", 1, { model: "claude-opus-5-5", effort: "low" })],
      deps(),
    );

    expect(session().responseCheck).toEqual({
      requested: { model: "claude-opus-5-5", effort: "low" },
      served: { model: null, effort: null },
    });
  });

  it("model/effort reports steer the display, never the check", () => {
    handleEngineEvents(
      [ev("launch", 1, { model: "claude-opus-5-5", effort: "xhigh" })],
      deps(),
    );
    handleEngineEvents(
      [ev("model", 2, "glm-5.3"), ev("effort", 3, "low")],
      deps(),
    );

    expect(session().activeModel).toBe("glm-5.3");
    expect(session().activeEffort).toBe("low");
    expect(session().responseCheck).toEqual({
      requested: { model: "claude-opus-5-5", effort: "xhigh" },
      served: { model: null, effort: null },
    });
  });

  it("a served report from an observed run keeps the request side open", () => {
    handleEngineEvents([ev("served", 1, { model: "claude-opus-5-5" })], deps());

    expect(session().responseCheck).toEqual({
      requested: { model: null, effort: null },
      served: { model: "claude-opus-5-5", effort: null },
    });
  });

  it("a settled turn keeps the check on its last assistant message", () => {
    useChatStore.setState({
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          streaming: true,
          turnStartedAt: Date.now() - 5000,
          messages: [
            { seq: 1, role: "user", text: "go", ts: null },
            { seq: 2, role: "assistant", text: "ok", ts: null, live: true, runId },
          ],
        },
      },
    });
    handleEngineEvents(
      [ev("launch", 1, { model: "gpt-6-astra", effort: "max" })],
      deps(),
    );
    handleEngineEvents(
      [ev("served", 2, { model: "gpt-5.6-luna", effort: "low" })],
      deps(),
    );
    handleEngineEvents([ev("done", 3, {})], deps());

    const assistant = session().messages.filter((m) => m.role === "assistant");
    expect(assistant).toHaveLength(1);
    expect(assistant[0].responseCheck).toEqual({
      requested: { model: "gpt-6-astra", effort: "max" },
      served: { model: "gpt-5.6-luna", effort: "low" },
    });
  });
});

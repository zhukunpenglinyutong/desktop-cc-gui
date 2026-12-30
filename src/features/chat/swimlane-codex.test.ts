import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import { deriveMainFlowSteps } from "./components/agent-task-steps/main-flow";
import { deriveSessionRunGraph } from "./components/agent-task-steps/run-graph";
import {
  codexCommand,
  codexCommandState,
  commandTitle,
  persistentCommand,
} from "./components/agent-task-steps/shell-commands";

function tool(text: string, args?: unknown, result?: unknown): Message {
  return { seq: 1, role: "tool", text, args, result, ts: "2026-01-01T00:00:00Z" };
}

function forms(command: string): Message[] {
  const wrapped = `/bin/zsh -lc '${command}'`;
  return [
    tool("exec_command", { cmd: command }),
    tool("exec_command", { command, cwd: "/ws" }),
    tool(command, { command, cwd: "/ws" }),
    tool(command, command),
    tool(command),
    tool(wrapped, { command: wrapped }),
    tool(wrapped),
    tool("shell", { command: ["/bin/zsh", "-lc", command] }),
  ];
}

describe("Codex command identity", () => {
  it("classifies raw, named and wrapped dev servers as the same persistent task", () => {
    for (const row of forms("pnpm dev")) {
      const command = codexCommand(row);
      expect(command).toBeDefined();
      expect(commandTitle(command!)).toBe("dev");
      expect(persistentCommand(command!)).toBe(true);
      expect(codexCommandState(row, true, true)).toBe("active");
      expect(codexCommandState(row, false, true)).toBe("stopped");
      expect(deriveMainFlowSteps([row], true, undefined, "codex")).toEqual([]);
    }
  });

  it("prefers complete arguments to a legacy truncated or decorated title", () => {
    const command = `/bin/zsh -lc 'pnpm test -- ${"用例".repeat(90)} · more'`;
    expect(codexCommand(tool(command.slice(0, 120), { command }))).toBe(command);
    expect(codexCommand(tool(command.slice(0, 120), command))).toBe(command);
    expect(codexCommand(tool("exec_command · test", { cmd: command }))).toBe(command);
  });

  it("keeps non-command tools and ordinary messages out of the command lifecycle", () => {
    for (const row of [
      { ...tool("pnpm dev"), role: "assistant" },
      tool("read_file", { path: "src/a.ts" }),
      tool("apply_patch", "patch contents"),
      tool("spawn_agent", { message: "pnpm dev" }),
      tool("search", { server: "example", tool: "search", arguments: { command: "pnpm dev" } }),
      tool("mcp__example__run", { command: "pnpm dev" }),
    ]) {
      expect(codexCommand(row)).toBeUndefined();
      expect(codexCommandState(row, true, false)).toBeUndefined();
    }
  });
});

describe("Codex command lifecycle", () => {
  it("projects the same exits from 100-row previews and the full 500-row Codex history page", () => {
    const exits = [0, 2];
    const commands = exits.map((exit, i) => ({
      ...tool("exec_command", { cmd: "pnpm dev" }), seq: i + 1, toolCallId: "server-" + i,
      result: "Wall time: 1 seconds\nProcess exited with code " + exit + "\nOutput:\n" + "x".repeat(1500),
    }));
    const reads = Array.from({ length: 110 }, (_, i) => ({ ...tool("Read", { path: "file" }, "ok"), seq: i + 3 }));
    // The history reader carries the header's numeric exit alongside the truncated log.
    const previews = commands.map((row, i) => ({
      ...row, result: { exitCode: exits[i], aggregatedOutput: row.result.slice(0, 1024), outputTruncated: true },
    }));
    const small = deriveSessionRunGraph(reads.slice(-100), previews, false, "codex");
    const full = deriveSessionRunGraph([...commands, ...reads].slice(-500), [], false, "codex");
    const project = (graph: typeof small) => graph.backgroundTasks.map(task => [task.toolCallId, task.state]);
    expect(project(small)).toEqual(project(full));
    expect(project(full)).toEqual([["server-0", "complete"], ["server-1", "failed"]]);
    for (const graph of [small, full]) {
      expect(graph.activeCount).toBe(0);
      expect(graph.completedCount).toBe(1);
    }
  });

  it("drops interrupted services from the pinned list and never counts them as completed", () => {
    for (const row of forms("pnpm dev")) {
      const command = { ...row, result: { aggregatedOutput: "ready", status: "running", partialResult: true } };
      const live = deriveSessionRunGraph([command], [], true, "codex");
      expect(live.mainSteps).toEqual([]);
      expect(live.persistentTasks).toMatchObject([{ label: "dev", state: "active", output: "ready" }]);
      const user = { ...tool("next turn"), role: "user", seq: 2 };
      for (const graph of [
        deriveSessionRunGraph([command], [], false, "codex"),
        deriveSessionRunGraph([command, user], [], true, "codex"),
        deriveSessionRunGraph([user], [command], true, "codex"),
      ]) {
        expect(graph.backgroundTasks).toMatchObject([{ state: "stopped", output: "ready" }]);
        expect(graph.persistentTasks).toEqual([]);
        expect(graph.completedCount).toBe(0);
      }
    }
  });

  it("counts only confirmed command completions for foreground and persistent rows", () => {
    for (const command of ["pnpm test", "pnpm dev"]) {
      for (const row of forms(command)) {
        for (const [result, state] of [[undefined, "stopped"], [{ exitCode: 0 }, "complete"], [{ exitCode: 2 }, "failed"]] as const) {
          const graph = deriveSessionRunGraph([{ ...row, result }], [], false, "codex");
          expect([...graph.mainSteps, ...graph.backgroundTasks]).toMatchObject([{ state }]);
          expect(graph.completedCount).toBe(state === "complete" ? 1 : 0);
        }
      }
    }
  });

  it.each([
    undefined, null, {}, "ready", { aggregatedOutput: "ready" }, { exitCode: null },
    { partialResult: true }, { status: "inProgress" }, { status: "running", aggregatedOutput: "ready" },
    { status: "running", partialResult: true, aggregatedOutput: "ready" },
    { aggregatedOutput: "Process exited with code 0" },
  ])("requires command-level evidence for %j", (result) => {
    const row = tool("exec_command", { cmd: "pnpm test" }, result);
    expect(codexCommandState(row, true, true)).toBe("active");
    for (const [current, streaming] of [[true, false], [false, true], [false, false]]) {
      expect(codexCommandState(row, current, streaming)).toBe("stopped");
    }
  });

  it("does not infer success from a later message, turn settlement or a history reload", () => {
    for (const row of forms("pnpm test")) {
      const rows = [row, { ...tool("next"), role: "assistant", seq: 2 }];
      const [active] = deriveMainFlowSteps(rows, true, undefined, "codex");
      expect(active).toMatchObject({ label: "runTests", state: "active" });
      expect(active.endedAtMs).toBeUndefined();
      const [stopped] = deriveMainFlowSteps(JSON.parse(JSON.stringify(rows)), false, undefined, "codex");
      expect(stopped).toMatchObject({ state: "stopped", endedAtMs: Date.parse(row.ts!) });
      expect(deriveMainFlowSteps([...rows, { ...tool("new"), role: "user", seq: 3 }], true, undefined, "codex")).toEqual([]);
    }
  });

  it("shows partial output until a terminal receipt replaces it", () => {
    const row = { ...tool("pnpm test", { command: "pnpm test" }), toolCallId: "tests" };
    const partial = { ...row, result: { aggregatedOutput: "2/3", partialResult: true } };
    const final = { ...row, result: { aggregatedOutput: "3/3", exitCode: 0 } };
    expect(deriveMainFlowSteps([partial], false, undefined, "codex")[0]).toMatchObject({
      state: "stopped", result: "2/3", stdout: "2/3",
    });
    expect(deriveMainFlowSteps([final], false, undefined, "codex")[0]).toMatchObject({
      state: "complete", result: "3/3",
    });
  });

  it.each([
    [{ status: "completed" }, "complete"],
    [{ success: true }, "complete"],
    [{ status: "running", exitCode: 0 }, "complete"],
    [{ exit_code: 0, error: {}, signal: 0 }, "complete"],
    [{ status: "paused" }, "paused"],
    [{ status: "stopped", exitCode: 0 }, "stopped"],
    [{ status: "interrupted" }, "stopped"],
    [{ status: "cancelled" }, "stopped"],
    [{ status: "declined" }, "failed"],
    [{ status: "failed", exitCode: null }, "failed"],
    [{ status: "completed", exit_code: -1 }, "failed"],
    [{ status: "timedOut" }, "failed"],
    [{ isError: true, exitCode: 0 }, "failed"],
    [{ success: false, exitCode: 0 }, "failed"],
    [{ failure: { message: "spawn failed" } }, "failed"],
    [{ signalCode: 9, exitCode: 0 }, "failed"],
  ] as const)("prioritizes %j over partial output", (evidence, state) => {
    const result = { aggregatedOutput: "ready", partialResult: true, ...evidence };
    for (const row of forms("pnpm test")) {
      for (const streaming of [true, false]) {
        expect(codexCommandState({ ...row, result }, false, streaming)).toBe(state);
        expect(deriveMainFlowSteps([{ ...row, result }], streaming, undefined, "codex")[0].state).toBe(state);
      }
    }
  });

  it("honors structured history exit codes without interpreting arbitrary log lines", () => {
    const state = (result: unknown) => codexCommandState(tool("exec_command", { cmd: "pnpm test" }, result), true, false);
    expect(state({ metadata: { exit_code: 0 }, output: "ok" })).toBe("complete");
    expect(state({ metadata: { exit_code: 1 }, output: "oops" })).toBe("failed");
    expect(state("Chunk ID: a721\nWall time: 0.5 seconds\nProcess exited with code 0\nOutput:\n")).toBe("complete");
    expect(state("Exit code: 2\nWall time: 1 seconds\nOutput:\noops")).toBe("failed");
    expect(state("log\nExit code: 0\nWall time: 1 seconds\nOutput:\n")).toBe("stopped");
  });

  it("reserves exit 1 for a single ripgrep no-match, even in a shell wrapper", () => {
    for (const row of forms("rg missing src")) {
      const state = (result: unknown) => codexCommandState({ ...row, result }, true, false);
      expect(state({ exitCode: 1, status: "failed" })).toBe("complete");
      expect(state({ exit_code: 1, status: "running", partialResult: true })).toBe("complete");
      expect(state({ exitCode: 2 })).toBe("failed");
      expect(state({ exitCode: 1, stderr: "command not found" })).toBe("failed");
      expect(state({ exitCode: 1, exit_signal: "SIGKILL" })).toBe("failed");
    }
    for (const command of ["rg missing src; false", "rg a | grep b", "pnpm test"]) {
      const row = tool("exec_command", { cmd: `/bin/zsh -lc '${command}'` }, { exitCode: 1 });
      expect(codexCommandState(row, true, true)).toBe("failed");
    }
  });

  it("retains the default engine behavior, explicit exclusions and non-command states", () => {
    const row = tool("exec_command", { cmd: "pnpm test" });
    expect(deriveMainFlowSteps([row], false)[0].state).toBe("complete");
    expect(deriveMainFlowSteps([row], false, undefined, "codex")[0].state).toBe("stopped");
    expect(deriveMainFlowSteps([row], false, undefined, "claude")[0].state).toBe("complete");
    expect(deriveMainFlowSteps([row], false, new Set([1]), "codex")).toEqual([]);
    expect(deriveMainFlowSteps([tool("read_file")], false, undefined, "codex")[0]).toMatchObject({
      label: "readFiles", state: "complete",
    });
  });
});

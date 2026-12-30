import { describe, expect, it } from "vitest";
import { mergeExternalSessions, preserveUnscannedSessions } from "./session-utils";
import { EMPTY_SESSION } from "./stream";
import type { SessionMeta } from "@/lib/ipc";

const meta = (overrides: Partial<SessionMeta>): SessionMeta => ({
  engine: "codex",
  sessionId: "s-1",
  workspacePath: "~/cxn",
  filePath: "/local/s-1.jsonl",
  fileSize: 1,
  fileMtimeMs: 1,
  title: "local",
  preview: "",
  createdAt: null,
  updatedAt: 1,
  messageCount: 1,
  pinned: false,
  customTitle: null,
  ...overrides,
});

describe("mergeExternalSessions", () => {
  it("keeps local rows untouched when there is nothing external", () => {
    const local = [meta({})];
    expect(mergeExternalSessions(local, [], ["~/cxn"])).toBe(local);
  });

  it("appends external rows inside registered workspaces only", () => {
    const external = [
      meta({ sessionId: "r-1", filePath: "", title: "remote" }),
      meta({ sessionId: "r-2", workspacePath: "~/nope" }),
    ];
    const merged = mergeExternalSessions([meta({})], external, ["~/cxn"]);
    expect(merged.map((m) => m.sessionId)).toEqual(["s-1", "r-1"]);
  });

  it("local wins on the same engine/sessionId/workspacePath", () => {
    const external = [meta({ title: "remote-dup", filePath: "" })];
    const merged = mergeExternalSessions([meta({})], external, ["~/cxn"]);
    expect(merged).toHaveLength(1);
    expect(merged[0]!.title).toBe("local");
  });

  it("keeps both local and remote rows when same engine/sessionId belong to different workspaces", () => {
    const local = [meta({ workspacePath: "/local/ws", title: "local" })];
    const external = [
      meta({
        workspacePath: "/remote/ws",
        filePath: "",
        remote: true,
        remotePath: "/home/dev/.codex/s-1.jsonl",
        title: "remote",
      }),
    ];
    const merged = mergeExternalSessions(local, external, ["/local/ws", "/remote/ws"]);
    expect(merged).toHaveLength(2);
    expect(merged.map((m) => [m.workspacePath, m.title])).toEqual([
      ["/local/ws", "local"],
      ["/remote/ws", "remote"],
    ]);
  });
});

describe("preserveUnscannedSessions", () => {
  it("does not resurrect a vanished session from another workspace sharing engine/sessionId", () => {
    const local = meta({ workspacePath: "/local/ws", title: "local" });
    const vanishedRemote = meta({
      workspacePath: "/remote/ws",
      filePath: "",
      remote: true,
      remotePath: "/home/dev/.codex/s-1.jsonl",
      title: "remote",
    });
    const bySession = {
      "codex/s-1": {
        ...EMPTY_SESSION,
        historySource: { workspacePath: "/local/ws", remote: false, filePath: local.filePath },
      },
    };
    const kept = preserveUnscannedSessions([local], [local, vanishedRemote], bySession);
    expect(kept).toEqual([local]);
  });

  it("retains an active remote session when historySource matches its remote route", () => {
    const remote = meta({
      workspacePath: "/remote/ws",
      filePath: "",
      remote: true,
      remotePath: "/home/dev/.codex/s-1.jsonl",
      title: "remote",
    });
    const bySession = {
      "codex/s-1": {
        ...EMPTY_SESSION,
        streaming: true,
        historySource: { workspacePath: "/remote/ws", remote: true, remotePath: remote.remotePath, filePath: "" },
      },
    };
    expect(preserveUnscannedSessions([], [remote], bySession)).toEqual([remote]);
  });
});

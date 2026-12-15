import { describe, expect, it } from "vitest";
import {
  mergeExternalSessions,
  setSessionCustomTitle,
} from "./session-utils";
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
});

describe("setSessionCustomTitle", () => {
  it("updates only the renamed session and normalizes its title", () => {
    const local = meta({ engine: "opencode", sessionId: "live" });
    const other = meta({ engine: "opencode", sessionId: "other" });
    const sessions = [local, other];
    const next = setSessionCustomTitle(
      sessions,
      "opencode",
      "live",
      "  新标题  ",
    );

    expect(next).not.toBe(sessions);
    expect(next[0]!.customTitle).toBe("新标题");
    expect(next[0]!.title).toBe("local");
    expect(next[1]).toBe(other);
  });

  it("clears a custom title and preserves identity when no row matches", () => {
    const local = meta({ customTitle: "旧标题" });
    expect(setSessionCustomTitle([local], "codex", "s-1", "  ")[0]!.customTitle).toBeNull();

    const sessions = [local];
    expect(setSessionCustomTitle(sessions, "opencode", "s-1", "title")).toBe(sessions);
  });
});

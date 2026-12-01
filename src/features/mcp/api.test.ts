import { beforeEach, describe, expect, it, vi } from "vitest";
import type { McpConfigEntry, McpServerInput } from "./types";

const transport = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@/lib/transport", () => ({ invoke: transport.invoke, isWeb: false, listen: async () => () => {} }));

import { mcpApi } from "./api";

const entry = {
  id: "claude_user:api",
  version: "file-version",
  entryVersion: "entry-version",
} as McpConfigEntry;
const input = { name: "api", transport: "stdio", command: "node" } as McpServerInput;
const sentVersion = () => transport.invoke.mock.lastCall?.[1].request.version;

describe("mcpApi versions", () => {
  beforeEach(() => {
    transport.invoke.mockReset();
    transport.invoke.mockResolvedValue({});
  });

  it("编辑、删除和回显用条目版本：同一文件别处的改动不算冲突", async () => {
    await mcpApi.getRawEntry(entry, null, null);
    expect(sentVersion()).toBe("entry-version");
    await mcpApi.updateEntry(entry, input, null);
    expect(sentVersion()).toBe("entry-version");
    await mcpApi.deleteEntry(entry, null);
    expect(sentVersion()).toBe("entry-version");
  });

  it("没有条目版本时退回文件版本；启停仍按文件版本", async () => {
    await mcpApi.deleteEntry({ ...entry, entryVersion: undefined }, null);
    expect(sentVersion()).toBe("file-version");
    await mcpApi.setEnabled(entry, false, null);
    expect(sentVersion()).toBe("file-version");
  });
});

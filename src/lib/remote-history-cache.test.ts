import { describe, expect, it, vi } from "vitest";
import { RemoteHistoryCache } from "./remote-history-cache";

type Page = Record<string, unknown>;
type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

const command = "load_session_page";

function latestArgs(sessionId: string, limit = 100): Record<string, unknown> {
  return { engine: "codex", sessionId, limit };
}

function olderArgs(sessionId: string, beforeSeq: number, limit = 100): Record<string, unknown> {
  return { ...latestArgs(sessionId, limit), beforeSeq };
}

function remoteLatestArgs(
  sessionId: string,
  workspacePath: string,
  remotePath: string,
  limit = 100,
): Record<string, unknown> {
  return { engine: "codex", sessionId, workspacePath, remotePath, limit };
}

function invokeWith(responses: Page[]): { invoke: Invoke; calls: Array<{ command: string; args?: Record<string, unknown> }> } {
  const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
  const invoke = vi.fn(async (name: string, args?: Record<string, unknown>) => {
    calls.push({ command: name, args });
    return responses.shift()!;
  }) as unknown as Invoke;
  return { invoke, calls };
}

function deferred<T>() {
  return Promise.withResolvers<T>();
}

function revisionPage(revision: string, text = revision) {
  return { historyRevision: revision, messages: [{ seq: 1, text }], subagentHistory: [], nextBefore: null };
}

function serve(page: Page | Promise<Page>): Invoke {
  return (async () => page) as Invoke;
}

async function requestedRevision(cache: RemoteHistoryCache, id: string) {
  let revision: unknown;
  const stop = new Error("Request captured");
  const observe: Invoke = async (_name, args) => {
    revision = args?.historyRevision;
    throw stop;
  };
  await expect(cache.request(command, latestArgs(id), observe)).rejects.toBe(stop);
  return revision;
}

describe("RemoteHistoryCache request parameters and eviction", () => {
  it.each([
    [command, latestArgs("explicit")],
    ["load_remote_session_page", remoteLatestArgs("explicit", "D:/team", "/work/team")],
  ] as const)("preserves both explicit revision spellings in %s", async (name, args) => {
    for (const field of ["historyRevision", "mobileHistoryRevision"]) {
      const callerArgs = { ...args, [field]: "external-revision" };
      const unchanged = { messages: [], historyRevision: "external-revision", historyUnchanged: true };
      const { invoke, calls } = invokeWith([unchanged]);
      const outcome = await new RemoteHistoryCache().request(name, callerArgs, invoke)
        .then((value) => ({ value }), (error: unknown) => ({ error }));
      expect(calls[0]?.args).toEqual(callerArgs);
      expect(outcome).toEqual({ value: unchanged });
    }
  });

  it("forwards a forced host reload and keeps its changed page for the next validation", async () => {
    const cache = new RemoteHistoryCache();
    const args = latestArgs("refresh");
    const old = revisionPage("old");
    const changed = revisionPage("new");
    const { invoke, calls } = invokeWith([
      old, changed, { historyUnchanged: true, historyRevision: "new", messages: [], nextBefore: null },
    ]);
    await cache.request(command, args, invoke);
    await expect(cache.request(command, { ...args, forceReload: true }, invoke)).resolves.toEqual(changed);
    await expect(cache.request(command, args, invoke)).resolves.toEqual(changed);
    expect(calls[1].args).toMatchObject({ forceReload: true, sessionId: "refresh" });
    expect(calls[2].args).toMatchObject({ historyRevision: "new" });
  });

  it("evicts the least recently validated page on the thirty-third distinct session", async () => {
    const cache = new RemoteHistoryCache();
    for (let i = 0; i < 32; i++) {
      await cache.request(command, latestArgs(String(i)), serve(revisionPage("v" + i)));
    }
    expect(await requestedRevision(cache, "0")).toBe("v0");
    await cache.request(command, latestArgs("0"), serve({ historyUnchanged: true, historyRevision: "v0" }));
    await cache.request(command, latestArgs("32"), serve(revisionPage("v32")));
    expect(await requestedRevision(cache, "0")).toBe("v0");
    expect(await requestedRevision(cache, "1")).toBe("");
    expect(await requestedRevision(cache, "2")).toBe("v2");
    expect(await requestedRevision(cache, "32")).toBe("v32");
  });

  it("retains a page at the memory limit and returns a larger page without caching it", async () => {
    const cache = new RemoteHistoryCache();
    const limit = 16 * 1024 * 1024;
    const overhead = JSON.stringify(revisionPage("size", "")).length;
    const atLimit = revisionPage("size", "a".repeat(limit / 2 - overhead));
    expect(JSON.stringify(atLimit).length * 2).toBe(limit);
    await cache.request(command, latestArgs("size"), serve(atLimit));
    expect(await requestedRevision(cache, "size")).toBe("size");
    const aboveLimit = revisionPage("size", atLimit.messages[0].text + "b");
    await expect(cache.request(command, latestArgs("size"), serve(aboveLimit))).resolves.toBe(aboveLimit);
    expect(await requestedRevision(cache, "size")).toBe("");
  });

  it("evicts old pages when several individually eligible pages cross the combined byte limit", async () => {
    const cache = new RemoteHistoryCache();
    const body = "会".repeat(3 * 1024 * 1024);
    for (const id of ["first", "second", "third"]) {
      await cache.request(command, latestArgs(id), serve(revisionPage(id, body)));
    }
    expect(await requestedRevision(cache, "first")).toBe("");
    expect(await requestedRevision(cache, "second")).toBe("second");
    expect(await requestedRevision(cache, "third")).toBe("third");
  });

  it.each(["legacy", "oversized"])("keeps a newer %s response effective when a prior request finishes late", async (type) => {
    const cache = new RemoteHistoryCache();
    const args = latestArgs("racing");
    await cache.request(command, args, serve(revisionPage("initial")));
    const late = deferred<Page>();
    const first = cache.request(command, args, serve(late.promise));
    const current = type === "legacy"
      ? { messages: [], subagentHistory: [], nextBefore: null }
      : revisionPage("large", "a".repeat(8 * 1024 * 1024));
    await expect(cache.request(command, args, serve(current))).resolves.toBe(current);
    const expired = revisionPage("old");
    late.resolve(expired);
    await expect(first).resolves.toBe(expired);
    expect(await requestedRevision(cache, "racing")).toBe("");
  });

  it("does not evict an active page when an old validation of an evicted page arrives", async () => {
    const cache = new RemoteHistoryCache();
    const args = latestArgs("evicted");
    const original = revisionPage("initial");
    await cache.request(command, args, serve(original));
    const late = deferred<Page>();
    const validation = cache.request(command, args, serve(late.promise));
    for (let i = 0; i < 32; i++) {
      await cache.request(command, latestArgs(String(i)), serve(revisionPage("v" + i)));
    }
    late.resolve({ historyUnchanged: true, historyRevision: "initial", messages: [], nextBefore: null });
    await expect(validation).resolves.toEqual(original);
    expect(await requestedRevision(cache, "0")).toBe("v0");
    expect(await requestedRevision(cache, "evicted")).toBe("");
  });
});

describe("RemoteHistoryCache", () => {
  it("sends an empty revision first and restores the complete cached page on unchanged confirmation", async () => {
    const cache = new RemoteHistoryCache();
    const fullPage: Page = {
      messages: [{ seq: 1, role: "assistant", text: "第一次回复" }],
      nextBefore: 17,
      subagentHistory: [{ seq: 2, role: "tool", text: "工具结果" }],
      latestUsage: { input_tokens: 123, output_tokens: 45 },
      historyRevision: "revision-a",
    };
    const unchanged: Page = {
      messages: [],
      nextBefore: null,
      historyRevision: "revision-a",
      historyUnchanged: true,
    };
    const { invoke, calls } = invokeWith([fullPage, unchanged]);

    const first = await cache.request<Page>(command, latestArgs("session-a"), invoke);
    const second = await cache.request<Page>(command, latestArgs("session-a"), invoke);

    expect(calls).toEqual([
      { command, args: { ...latestArgs("session-a"), historyRevision: "" } },
      { command, args: { ...latestArgs("session-a"), historyRevision: "revision-a" } },
    ]);
    expect(first).toEqual(fullPage);
    expect(second).toEqual(fullPage);
    expect(second.messages).toHaveLength(1);
    expect(second.subagentHistory).toEqual(fullPage.subagentHistory);
    expect(second.latestUsage).toEqual(fullPage.latestUsage);
  });

  it("replaces the cached page and revision when the server reports changed content", async () => {
    const cache = new RemoteHistoryCache();
    const changedPage: Page = {
      messages: [{ seq: 3, role: "assistant", text: "更新后的回复" }],
      nextBefore: null,
      subagentHistory: [],
      latestUsage: { input_tokens: 222 },
      historyRevision: "revision-b",
    };
    const { invoke, calls } = invokeWith([
      {
        messages: [{ seq: 1, role: "assistant", text: "旧回复" }],
        nextBefore: 3,
        subagentHistory: [],
        latestUsage: { input_tokens: 111 },
        historyRevision: "revision-a",
      },
      changedPage,
    ]);

    await cache.request<Page>(command, latestArgs("session-a"), invoke);
    const result = await cache.request<Page>(command, latestArgs("session-a"), invoke);

    expect(calls[1]).toEqual({
      command,
      args: { ...latestArgs("session-a"), historyRevision: "revision-a" },
    });
    expect(result).toEqual(changedPage);
  });

  it("isolates sessions and page sizes, and does not add a revision to older pages", async () => {
    const cache = new RemoteHistoryCache();
    const { invoke, calls } = invokeWith([
      {
        messages: [{ seq: 1 }],
        nextBefore: null,
        subagentHistory: [],
        historyRevision: "session-a-100",
      },
      {
        messages: [{ seq: 2 }],
        nextBefore: null,
        subagentHistory: [],
        historyRevision: "session-b-100",
      },
      {
        messages: [{ seq: 3 }],
        nextBefore: 1,
        subagentHistory: [],
      },
      {
        messages: [{ seq: 4 }],
        nextBefore: null,
        subagentHistory: [],
        historyRevision: "session-a-50",
      },
      {
        messages: [{ seq: 5 }],
        nextBefore: null,
        subagentHistory: [],
        historyRevision: "session-a-100-new",
      },
    ]);

    await cache.request<Page>(command, latestArgs("session-a", 100), invoke);
    await cache.request<Page>(command, latestArgs("session-b", 100), invoke);
    await cache.request<Page>(command, olderArgs("session-a", 4, 100), invoke);
    await cache.request<Page>(command, latestArgs("session-a", 50), invoke);
    await cache.request<Page>(command, latestArgs("session-a", 100), invoke);

    expect(calls).toEqual([
      { command, args: { ...latestArgs("session-a", 100), historyRevision: "" } },
      { command, args: { ...latestArgs("session-b", 100), historyRevision: "" } },
      { command, args: olderArgs("session-a", 4, 100) },
      { command, args: { ...latestArgs("session-a", 50), historyRevision: "" } },
      { command, args: { ...latestArgs("session-a", 100), historyRevision: "session-a-100" } },
    ]);
  });

  it("keeps a complete response from a legacy server that returns no revision", async () => {
    const cache = new RemoteHistoryCache();
    const legacyPage: Page = {
      messages: [{ seq: 1, role: "assistant", text: "旧服务端" }],
      nextBefore: null,
      subagentHistory: [{ seq: 2, role: "tool", text: "附加记录" }],
      latestUsage: { input_tokens: 9 },
    };
    const { invoke, calls } = invokeWith([legacyPage, legacyPage]);

    expect(await cache.request<Page>(command, latestArgs("legacy"), invoke)).toEqual(legacyPage);
    expect(await cache.request<Page>(command, latestArgs("legacy"), invoke)).toEqual(legacyPage);
    expect(calls).toEqual([
      { command, args: { ...latestArgs("legacy"), historyRevision: "" } },
      { command, args: { ...latestArgs("legacy"), historyRevision: "" } },
    ]);
  });

  it("does not let an older out-of-order response overwrite the newer cached page", async () => {
    const cache = new RemoteHistoryCache();
    const older = deferred<Page>();
    const newer = deferred<Page>();
    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const responses = [older.promise, newer.promise];
    const invoke = vi.fn((name: string, args?: Record<string, unknown>) => {
      calls.push({ command: name, args });
      return responses.shift()!;
    }) as unknown as Invoke;
    const olderRequest = cache.request<Page>(command, latestArgs("session-a"), invoke);
    const newerRequest = cache.request<Page>(command, latestArgs("session-a"), invoke);

    const newerPage: Page = {
      messages: [{ seq: 2, text: "较新" }],
      nextBefore: null,
      subagentHistory: [],
      latestUsage: { input_tokens: 2 },
      historyRevision: "revision-new",
    };
    newer.resolve(newerPage);
    expect(await newerRequest).toEqual(newerPage);

    const olderPage: Page = {
      messages: [{ seq: 1, text: "较旧" }],
      nextBefore: null,
      subagentHistory: [],
      latestUsage: { input_tokens: 1 },
      historyRevision: "revision-old",
    };
    older.resolve(olderPage);
    expect(await olderRequest).toEqual(olderPage);

    const final = deferred<Page>();
    const invokeLatest = ((name: string, args?: Record<string, unknown>) => {
      calls.push({ command: name, args });
      return final.promise;
    }) as unknown as Invoke;
    const latestRequest = cache.request<Page>(command, latestArgs("session-a"), invokeLatest);
    expect(calls[2]).toEqual({
      command,
      args: { ...latestArgs("session-a"), historyRevision: "revision-new" },
    });
    const unchanged = {
      messages: [],
      nextBefore: null,
      historyRevision: "revision-new",
      historyUnchanged: true,
    };
    final.resolve(unchanged);
    expect(await latestRequest).toEqual(newerPage);
  });

  it("isolates remote histories by workspace and remote path", async () => {
    const cache = new RemoteHistoryCache();
    const remoteA = remoteLatestArgs("session-a", "workspace-a", "/home/a");
    const remoteB = remoteLatestArgs("session-a", "workspace-a", "/home/b");
    const remoteC = remoteLatestArgs("session-a", "workspace-b", "/home/a");
    const pageA: Page = {
      messages: [{ seq: 1, text: "远程主机 A" }],
      nextBefore: null,
      subagentHistory: [],
      historyRevision: "remote-a",
    };
    const pageB: Page = {
      messages: [{ seq: 2, text: "远程主机 B" }],
      nextBefore: null,
      subagentHistory: [],
      historyRevision: "remote-b",
    };
    const pageC: Page = {
      messages: [{ seq: 3, text: "远程工作区 C" }],
      nextBefore: null,
      subagentHistory: [],
      historyRevision: "remote-c",
    };
    const { invoke, calls } = invokeWith([
      pageA,
      pageB,
      pageC,
      {
        messages: [],
        nextBefore: null,
        historyRevision: "remote-a",
        historyUnchanged: true,
      },
    ]);

    await cache.request<Page>("load_remote_session_page", remoteA, invoke);
    await cache.request<Page>("load_remote_session_page", remoteB, invoke);
    expect(await cache.request<Page>("load_remote_session_page", remoteC, invoke)).toEqual(pageC);
    const result = await cache.request<Page>("load_remote_session_page", remoteA, invoke);

    expect(calls).toEqual([
      { command: "load_remote_session_page", args: { ...remoteA, historyRevision: "" } },
      { command: "load_remote_session_page", args: { ...remoteB, historyRevision: "" } },
      { command: "load_remote_session_page", args: { ...remoteC, historyRevision: "" } },
      { command: "load_remote_session_page", args: { ...remoteA, historyRevision: "remote-a" } },
    ]);
    expect(result).toEqual(pageA);
  });

  it("rejects an unchanged confirmation for a different revision and preserves the cached page", async () => {
    const cache = new RemoteHistoryCache();
    const cachedPage: Page = {
      messages: [{ seq: 1, text: "已缓存" }],
      nextBefore: null,
      subagentHistory: [],
      historyRevision: "revision-a",
    };
    const { invoke, calls } = invokeWith([
      cachedPage,
      {
        messages: [],
        nextBefore: null,
        historyRevision: "revision-b",
        historyUnchanged: true,
      },
      {
        messages: [],
        nextBefore: null,
        historyRevision: "revision-a",
        historyUnchanged: true,
      },
    ]);

    await cache.request<Page>(command, latestArgs("session-a"), invoke);
    await expect(cache.request<Page>(command, latestArgs("session-a"), invoke))
      .rejects.toThrow("Remote history confirmation does not match a cached page");
    expect(await cache.request<Page>(command, latestArgs("session-a"), invoke)).toEqual(cachedPage);
    expect(calls).toEqual([
      { command, args: { ...latestArgs("session-a"), historyRevision: "" } },
      { command, args: { ...latestArgs("session-a"), historyRevision: "revision-a" } },
      { command, args: { ...latestArgs("session-a"), historyRevision: "revision-a" } },
    ]);
  });
});

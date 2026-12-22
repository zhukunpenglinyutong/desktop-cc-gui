import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AGENT_STATUS_ROLE, ipc, type Message, type SessionMeta } from "@/lib/ipc";
import { buildBotBlock } from "./components/agent-block";
import { COMPACT_COMMAND_TEXT, COMPACT_SUMMARY_ROLE } from "./internal-rows";
import { sessionKey, useChatStore } from "./store";
import type { SessionState } from "./store/stream";

const platformState = vi.hoisted(() => ({ isWeb: false }));
vi.mock("@/lib/platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/platform")>();
  return {
    ...actual,
    get isWeb() {
      return platformState.isWeb;
    },
  };
});

import {
  buildExportFilename,
  DEFAULT_EXPORT_MARKDOWN_OPTIONS,
  EXPORT_MARKDOWN_PREFS_KEY,
  fencedCodeBlock,
  formatSessionMarkdown,
  MAX_TOOL_PAYLOAD_CHARS,
  readExportMarkdownPrefs,
  resolveSessionMessagesForExport,
  saveSessionMarkdownFile,
  stripUserEnvelopes,
  workspaceDisplayName,
  writeExportMarkdownPrefs,
  type ExportMarkdownLabels,
} from "./export-markdown";

const LABELS: ExportMarkdownLabels = {
  untitledSession: "Untitled session",
  metaEngine: "Engine",
  metaWorkspace: "Workspace",
  metaSessionId: "Session ID",
  metaExportedAt: "Exported at",
  roleUser: "User",
  roleAssistant: "Assistant",
  thinkingSummary: "Thinking",
  toolSummary: (name, path) => (path ? `Tool: ${name} (${path})` : `Tool: ${name}`),
  toolArgsLabel: "Arguments",
  toolResultLabel: "Result",
  toolOutputTruncated: (count) => `${count} characters omitted`,
  attachedImages: (count) => `[${count} attached image(s)]`,
  compactedMarker: "Context compacted",
};

function makeSession(overrides: Partial<SessionMeta> = {}): SessionMeta {
  return {
    engine: "claude",
    sessionId: "abc12345-6789-0000",
    workspacePath: "/Users/alice/projects/desktop-cc-gui",
    filePath: "/Users/alice/.claude/projects/x/abc12345.jsonl",
    fileSize: 1024,
    fileMtimeMs: 1_700_000_000_000,
    title: "Implement Markdown Export",
    preview: "Let's export this session",
    createdAt: 1_700_000_000_000,
    updatedAt: 1_700_000_000_000,
    messageCount: 4,
    pinned: false,
    customTitle: null,
    ...overrides,
  };
}

function makeSessionState(overrides: Partial<SessionState> = {}): SessionState {
  return {
    messages: [],
    subagentHistory: [],
    loading: false,
    streaming: false,
    turnStartedAt: null,
    error: null,
    nextBefore: null,
    usage: null,
    turnUsage: null,
    retry: null,
    queue: [],
    hasLiveRun: false,
    activeRunId: null,
    ...overrides,
  } as SessionState;
}

function msg(overrides: Partial<Message> & Pick<Message, "seq" | "role" | "text">): Message {
  return {
    ts: null,
    ...overrides,
  };
}

describe("export-markdown preferences", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("defaults both thinking and tools to false and persists changes", () => {
    expect(readExportMarkdownPrefs()).toEqual(DEFAULT_EXPORT_MARKDOWN_OPTIONS);
    writeExportMarkdownPrefs({ includeThinking: true, includeTools: false });
    expect(readExportMarkdownPrefs()).toEqual({ includeThinking: true, includeTools: false });
    window.localStorage.setItem(EXPORT_MARKDOWN_PREFS_KEY, "{broken-json");
    expect(readExportMarkdownPrefs()).toEqual(DEFAULT_EXPORT_MARKDOWN_OPTIONS);
  });
});

describe("buildExportFilename & workspaceDisplayName", () => {
  it("extracts only the leaf workspace directory name across platforms", () => {
    expect(workspaceDisplayName("/Users/alice/work/my-app/")).toBe("my-app");
    expect(workspaceDisplayName("C:\\Users\\alice\\work\\my-app\\")).toBe("my-app");
    expect(workspaceDisplayName("")).toBe("");
  });

  it("sanitizes illegal characters, Windows reserved names, and falls back to session id", () => {
    const fixedNow = new Date(2026, 11, 22, 10, 0, 0);
    expect(
      buildExportFilename(
        makeSession({ title: 'Fix: "foo/bar"? <baz>* | test' }),
        fixedNow,
      ),
    ).toBe("Fix-foo-bar-baz-test-20261222.md");

    expect(
      buildExportFilename(
        makeSession({ title: "CON", customTitle: null, sessionId: "deadbeef-1234" }),
        fixedNow,
      ),
    ).toBe("session-deadbeef-20261222.md");

    expect(
      buildExportFilename(
        makeSession({ title: "原始标题", customTitle: "自定义 标题" }),
        fixedNow,
      ),
    ).toBe("自定义-标题-20261222.md");

    // Multibyte emoji truncation at 60 code points must never leave lone surrogates.
    const emojiName = buildExportFilename(
      makeSession({ title: "🚀".repeat(70), customTitle: null }),
      fixedNow,
    );
    expect(emojiName).toBe(`${"🚀".repeat(60)}-20261222.md`);
  });
});

describe("stripUserEnvelopes & fencedCodeBlock", () => {
  it("strips leading context, user_query wrapper, and internal tail while preserving multiline Markdown", () => {
    const raw = [
      "<environment_context><cwd>/tmp</cwd></environment_context>",
      "<user_query>First line\n\n- item 1\n- item 2</user_query>",
      "",
      "[CCGUI internal system-tail]",
      "hidden footer",
    ].join("\n");
    expect(stripUserEnvelopes(raw)).toEqual({
      text: "First line\n\n- item 1\n- item 2",
      agentName: undefined,
    });
  });

  it("picks a fence longer than any backtick run inside the payload", () => {
    const block = fencedCodeBlock("before\n````ts\nconst x = 1;\n````\nafter", "markdown");
    expect(block.startsWith("`````markdown\n")).toBe(true);
    expect(block.endsWith("\n`````")).toBe(true);
  });
});

describe("formatSessionMarkdown", () => {
  const fixedNow = new Date(2026, 11, 22, 18, 30, 0);

  it("exports clean user/assistant conversation by default and excludes thinking, tools, and ephemeral rows", () => {
    const messages: Message[] = [
      msg({ seq: 1, role: "user", text: "Hello\nworld", images: ["ccgui-image:a.png", "ccgui-image:b.png"] }),
      msg({ seq: 2, role: "thinking", text: "Let me think deeply" }),
      msg({ seq: 3, role: "tool", text: "read_file", path: "src/app.ts", args: { path: "src/app.ts" }, result: "file body" }),
      msg({ seq: 4, role: "grant", text: "grant card" }),
      msg({ seq: 5, role: "question", text: "question card" }),
      msg({ seq: 6, role: "plan_review", text: "plan card" }),
      msg({ seq: 7, role: AGENT_STATUS_ROLE, text: "hidden status" }),
      msg({ seq: 8, role: "assistant", text: "Here is the answer.", model: "claude-sonnet-4" }),
      msg({ seq: 9, role: "user", text: COMPACT_COMMAND_TEXT }),
      msg({ seq: 10, role: COMPACT_SUMMARY_ROLE, text: "Internal summary text" }),
      msg({ seq: 11, role: "user", text: "Follow up" }),
      msg({ seq: 12, role: "assistant", text: "Done." }),
    ];

    const result = formatSessionMarkdown(
      makeSession(),
      messages,
      { includeThinking: false, includeTools: false },
      LABELS,
      fixedNow,
    );

    expect(result.exportedCount).toBe(4);
    expect(result.markdown).toContain("# Implement Markdown Export");
    expect(result.markdown).toContain("- **Workspace**: `desktop-cc-gui`");
    expect(result.markdown).not.toContain("/Users/alice");
    expect(result.markdown).toContain("Hello\nworld");
    expect(result.markdown).toContain("*[2 attached image(s)]*");
    expect(result.markdown).toContain("## Assistant · *claude-sonnet-4*");
    expect(result.markdown).toContain("Here is the answer.");
    expect(result.markdown).toContain("> *Context compacted*");
    expect(result.markdown).not.toContain("Let me think deeply");
    expect(result.markdown).not.toContain("read_file");
    expect(result.markdown).not.toContain("grant card");
    expect(result.markdown).not.toContain("Internal summary text");
  });

  it("merges consecutive thinking/tool/assistant rows into one assistant turn and truncates huge tool output", () => {
    const hugeOutput = "x".repeat(MAX_TOOL_PAYLOAD_CHARS + 250);
    const messages: Message[] = [
      msg({ seq: 1, role: "user", text: "Inspect <config>" }),
      msg({ seq: 2, role: "thinking", text: "Step 1 thought" }),
      msg({ seq: 3, role: "thinking", text: "Step 2 thought" }),
      msg({
        seq: 4,
        role: "tool",
        text: "run<cmd>",
        path: "a/<b&c>.ts",
        args: { cmd: "cat file" },
        result: hugeOutput,
      }),
      msg({ seq: 5, role: "assistant", text: "Final summary", model: "gpt-5" }),
    ];

    const result = formatSessionMarkdown(
      makeSession({ engine: "codex" }),
      messages,
      { includeThinking: true, includeTools: true },
      LABELS,
      fixedNow,
    );

    expect(result.exportedCount).toBe(5);
    expect(result.markdown.match(/^## Assistant/gm)).toHaveLength(1);
    expect(result.markdown.match(/<summary>Thinking<\/summary>/g)).toHaveLength(1);
    expect(result.markdown).toContain("Step 1 thought\n\nStep 2 thought");
    expect(result.markdown).toContain("<summary>Tool: run&lt;cmd&gt; (a/&lt;b&amp;c&gt;.ts)</summary>");
    expect(result.markdown).toContain("250 characters omitted");
    expect(result.markdown).toContain("Final summary");
  });

  it("neutralizes literal </details> inside thinking, formats agent blocks and empty tool calls", () => {
    const agentPrompt = `Review this PR${buildBotBlock({
      name: "Reviewer",
      icon: "🔍",
      body: "Internal bot instructions",
    })}`;
    const messages: Message[] = [
      msg({ seq: 1, role: "user", text: agentPrompt }),
      msg({ seq: 2, role: "thinking", text: "Avoid raw </details> and </DETAILS > closing early" }),
      msg({ seq: 3, role: "tool", text: "noop_tool" }),
      msg({ seq: 4, role: "assistant", text: "Looks good." }),
    ];

    const result = formatSessionMarkdown(
      makeSession(),
      messages,
      { includeThinking: true, includeTools: true },
      LABELS,
      fixedNow,
    );

    expect(result.markdown).toContain("## User · *@Reviewer*");
    expect(result.markdown).toContain("Review this PR");
    expect(result.markdown).not.toContain("Internal bot instructions");
    expect(result.markdown).toContain("Avoid raw &lt;/details&gt; and &lt;/details&gt; closing early");
    expect(result.markdown.match(/<\/details>/g)).toHaveLength(2);
    expect(result.markdown).toContain("<details>\n<summary>Tool: noop_tool</summary>\n</details>");
  });

  it("returns exportedCount 0 when only non-exportable internal rows exist", () => {
    const result = formatSessionMarkdown(
      makeSession(),
      [
        msg({ seq: 1, role: AGENT_STATUS_ROLE, text: "status" }),
        msg({ seq: 2, role: "thinking", text: "hidden when disabled" }),
      ],
      { includeThinking: false, includeTools: false },
      LABELS,
      fixedNow,
    );
    expect(result).toEqual({ markdown: "", exportedCount: 0 });
  });
});

describe("resolveSessionMessagesForExport & saveSessionMarkdownFile", () => {
  beforeEach(() => {
    platformState.isWeb = false;
  });

  afterEach(() => {
    vi.restoreAllMocks();
    useChatStore.setState({ bySession: {} });
  });

  it("reuses complete in-memory messages while streaming or before persistence", async () => {
    const session = makeSession();
    const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
    const inMemory = [msg({ seq: 1, role: "user", text: "live prompt" })];
    useChatStore.setState({
      bySession: {
        [key]: makeSessionState({
          messages: inMemory,
          streaming: true,
          nextBefore: null,
        }),
      },
    });
    const spy = vi.spyOn(ipc, "loadAllSessionMessages");

    const resolved = await resolveSessionMessagesForExport(session);
    expect(resolved).toBe(inMemory);
    expect(spy).not.toHaveBeenCalled();

    // Unpersisted session (empty filePath, not remote) also reuses complete memory.
    const unpersisted = makeSession({ filePath: "", remote: false });
    useChatStore.setState({
      bySession: {
        [key]: makeSessionState({
          messages: inMemory,
          streaming: false,
          nextBefore: null,
        }),
      },
    });
    await expect(resolveSessionMessagesForExport(unpersisted)).resolves.toBe(inMemory);
    expect(spy).not.toHaveBeenCalled();
  });

  it("falls back to backend for idle persisted sessions, evicted/dropped caches, and observed-only tails", async () => {
    const session = makeSession();
    const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
    const full = [
      msg({ seq: 1, role: "user", text: "from disk 1" }),
      msg({ seq: 2, role: "assistant", text: "from disk 2" }),
    ];
    const spy = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(full);

    // 1. Idle persisted session always reads fresh backend parse.
    useChatStore.setState({
      bySession: {
        [key]: makeSessionState({
          messages: [msg({ seq: 1, role: "user", text: "stale cache" })],
          streaming: false,
          nextBefore: null,
        }),
      },
    });
    await expect(resolveSessionMessagesForExport(session)).resolves.toEqual(full);

    // 2. Evicted cache (only pending cards left) must not short-circuit.
    useChatStore.setState({
      bySession: {
        [key]: makeSessionState({
          messages: [msg({ seq: 1, role: "question", text: "pending card" })],
          streaming: true,
          historyEvicted: true,
          nextBefore: null,
        }),
      },
    });
    await expect(resolveSessionMessagesForExport(session)).resolves.toEqual(full);

    // 3. Dropped early deltas (recoverEarlyHistory) must not short-circuit.
    useChatStore.setState({
      bySession: {
        [key]: makeSessionState({
          messages: [msg({ seq: 1, role: "user", text: "partial" })],
          streaming: true,
          recoverEarlyHistory: true,
          nextBefore: null,
        }),
      },
    });
    await expect(resolveSessionMessagesForExport(session)).resolves.toEqual(full);

    // 4. Observed-only mid-session tail without user rows must not short-circuit.
    useChatStore.setState({
      bySession: {
        [key]: makeSessionState({
          messages: [msg({ seq: 9, role: "assistant", text: "tail chunk", observedTurn: 1 })],
          streaming: true,
          nextBefore: null,
        }),
      },
    });
    await expect(resolveSessionMessagesForExport(session)).resolves.toEqual(full);

    expect(spy).toHaveBeenCalledTimes(4);
  });

  it("fetches full transcript from backend when older pages are unloaded or session is remote", async () => {
    const session = makeSession({
      remote: true,
      remotePath: "/home/dev/.claude/projects/p/abc12345.jsonl",
    });
    const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
    useChatStore.setState({
      bySession: {
        [key]: makeSessionState({
          messages: [msg({ seq: 50, role: "user", text: "tail only" })],
          nextBefore: 50,
        }),
      },
    });
    const full = [
      msg({ seq: 1, role: "user", text: "first" }),
      msg({ seq: 50, role: "user", text: "tail only" }),
    ];
    const spy = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(full);

    const resolved = await resolveSessionMessagesForExport(session);
    expect(resolved).toEqual(full);
    expect(spy).toHaveBeenCalledWith(
      session.engine,
      session.sessionId,
      session.workspacePath,
      session.remotePath,
    );
  });

  it("delegates desktop saves to ipc.saveMarkdownExport and handles cancel", async () => {
    platformState.isWeb = false;
    const spy = vi
      .spyOn(ipc, "saveMarkdownExport")
      .mockResolvedValueOnce("/Users/alice/Desktop/chat.md")
      .mockResolvedValueOnce(null);

    await expect(saveSessionMarkdownFile("# Hi\n", "chat.md", "Export")).resolves.toEqual({
      status: "saved",
      path: "/Users/alice/Desktop/chat.md",
    });
    await expect(saveSessionMarkdownFile("# Hi\n", "chat.md", "Export")).resolves.toEqual({
      status: "cancelled",
    });
    expect(spy).toHaveBeenCalledTimes(2);
  });

  it("triggers browser download on web without calling desktop save command", async () => {
    platformState.isWeb = true;
    const saveSpy = vi.spyOn(ipc, "saveMarkdownExport");
    const createUrl = vi.fn(() => "blob:test-md");
    const revokeUrl = vi.fn();
    const origCreate = URL.createObjectURL;
    const origRevoke = URL.revokeObjectURL;
    Object.defineProperty(URL, "createObjectURL", { value: createUrl, configurable: true, writable: true });
    Object.defineProperty(URL, "revokeObjectURL", { value: revokeUrl, configurable: true, writable: true });
    const clickSpy = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});

    try {
      const result = await saveSessionMarkdownFile("# Web\n", "web.md", "Export");
      expect(result).toEqual({ status: "downloaded", filename: "web.md" });
      expect(createUrl).toHaveBeenCalledTimes(1);
      expect(clickSpy).toHaveBeenCalledTimes(1);
      expect(saveSpy).not.toHaveBeenCalled();
    } finally {
      Object.defineProperty(URL, "createObjectURL", { value: origCreate, configurable: true, writable: true });
      Object.defineProperty(URL, "revokeObjectURL", { value: origRevoke, configurable: true, writable: true });
    }
  });
});

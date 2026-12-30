import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import fc from "fast-check";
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
  closeOpenFence,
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
  it.each([
    "    const indented = true;",
    "~~~md\n\n[CCGUI internal request-tail]\nexample\n~~~\n\nAfter",
    "~~~md\n\n## Agent Role and Instructions\n\nAgent Name: Sample\n~~~\n\nAfter",
    '{"type":"user","text":"[CCGUI internal system-tail]"}',
    "\uFEFFIntro\n\n~~~js\nconst a = 1;",
    "~~~md" + buildBotBlock({ name: "Sample", body: "example" }) + "\n~~~\n\nAfter",
  ])("preserves literal user content and the following speaker %#", (text) => {
    const { markdown } = formatSessionMarkdown(makeSession(), [
      msg({ seq: 1, role: "user", text }),
      msg({ seq: 2, role: "assistant", text: "Next reply" }),
    ], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS);
    expect(markdown).toContain(text);
    const html = renderToStaticMarkup(createElement(Markdown, null, markdown));
    expect(html).toMatch(/<h2>Assistant<\/h2>\s*<p>Next reply<\/p>/);
  });

  it("enforces the UTF-8 limit after adding headings and metadata", () => {
    const text = "😀".repeat(8 * 1024 * 1024);
    expect(() => formatSessionMarkdown(makeSession(), [msg({ seq: 1, role: "assistant", text })],
      DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS)).toThrow(/32 MiB/);
  });

  it("preserves image position in merged replies and omits legacy image sources", () => {
    const { markdown } = formatSessionMarkdown(makeSession(), [
      msg({ seq: 1, role: "user", text: "", images: ["C:/private/pic.png"] }),
      msg({ seq: 2, role: "assistant", text: "Before", images: ["data:image/png;base64,payload"] }),
      msg({ seq: 3, role: "assistant", text: "After", imageCount: 0, images: ["unused"] }),
    ], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS);
    expect(markdown.match(/\[1 attached image\(s\)\]/g)).toHaveLength(2);
    expect(markdown).toContain("Before\n\n*[1 attached image(s)]*\n\nAfter");
    expect(markdown).not.toMatch(/C:\/private|base64|payload|unused/);
  });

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

  it("uses verified badges and count-only image rows without serializing image references", () => {
    const prompt = `Question${buildBotBlock({
      name: "Reviewer",
      icon: "🔍",
      botId: "bot-placeholder",
      body: "private instructions",
    })}`;
    const result = formatSessionMarkdown(
      makeSession(),
      [
        msg({
          seq: 1,
          role: "user",
          text: prompt,
          agentBadge: { name: "Reviewer", icon: "🔍", botId: "bot-placeholder" },
          imageCount: 0,
          images: ["data:image/png;base64,test-placeholder"],
        }),
        msg({ seq: 2, role: "assistant", text: "", imageCount: 2 }),
      ],
      DEFAULT_EXPORT_MARKDOWN_OPTIONS,
      LABELS,
      fixedNow,
    );

    expect(result.exportedCount).toBe(2);
    expect(result.markdown).toContain("## User · *@Reviewer*");
    expect(result.markdown).toContain("Question");
    expect(result.markdown).toContain("*[2 attached image(s)]*");
    expect(result.markdown).not.toContain("private instructions");
    expect(result.markdown).not.toMatch(/base64|test-placeholder|data:image/);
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
    useChatStore.setState({ sessions: [], bySession: {}, streamingByKey: {}, active: null });
  });

  it("checks persisted history even while streaming and only trusts memory before persistence", async () => {
    const session = makeSession();
    const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
    const inMemory = [msg({ seq: 1, role: "user", text: "live prompt" })];
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: inMemory,
          streaming: true,
          nextBefore: null,
        }),
      },
    });
    const full = [msg({ seq: 1, role: "user", text: "Q1" }), msg({ seq: 2, role: "assistant", text: "A1" }), ...inMemory];
    const spy = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValueOnce(full)
      .mockRejectedValueOnce(new Error("export_opencode_limit"));
    await expect(resolveSessionMessagesForExport(session)).resolves.toEqual(full);
    await expect(resolveSessionMessagesForExport(session)).rejects.toThrow("export_opencode_limit");
    expect(spy).toHaveBeenCalledTimes(2);
    spy.mockClear();

    // Unpersisted session (empty filePath, not remote) also reuses complete memory.
    const unpersisted = makeSession({ filePath: "", remote: false });
    useChatStore.setState({
      sessions: [],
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
      sessions: [session],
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
      sessions: [session],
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
      undefined,
      undefined,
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

    vi.useFakeTimers();
    try {
      const result = await saveSessionMarkdownFile("# Web\n", "web.md", "Export");
      expect(result).toEqual({ status: "downloaded", filename: "web.md" });
      expect(createUrl).toHaveBeenCalledTimes(1);
      expect(clickSpy).toHaveBeenCalledTimes(1);
      expect(saveSpy).not.toHaveBeenCalled();
      vi.advanceTimersByTime(1000);
      expect(revokeUrl).toHaveBeenCalledExactlyOnceWith("blob:test-md");
    } finally {
      vi.useRealTimers();
      Object.defineProperty(URL, "createObjectURL", { value: origCreate, configurable: true, writable: true });
      Object.defineProperty(URL, "revokeObjectURL", { value: origRevoke, configurable: true, writable: true });
    }
  });
});

it("rejects a missing remote path before local IPC or memory fallback", async () => {
  const spy = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue([]);
  try {
    await expect(resolveSessionMessagesForExport(makeSession({ remote: true }))).rejects.toThrow();
    expect(spy).not.toHaveBeenCalled();
  } finally {
    spy.mockRestore();
  }
});

it("rereads missing cross-device prompts and joins only a matching live suffix", async () => {
  const session = makeSession();
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const q1 = msg({ seq: 1, role: "user", text: "Q1" });
  const a1 = msg({ seq: 2, role: "assistant", text: "A1" });
  const q2 = msg({ seq: 3, role: "user", text: "Q2" });
  const a2 = msg({ seq: 4, role: "assistant", text: "A2 中文🙂" });
  const all = [q1, a1, q2, a2];
  const spy = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(all);
  const stream = (messages: Message[], nextBefore: number | null) =>
    useChatStore.setState({
      sessions: [session],
      bySession: { [key]: makeSessionState({ messages, streaming: true, nextBefore }) },
    });
  try {
    stream([q1, a1, { ...a2, observedTurn: 2 }], null);
    expect(await resolveSessionMessagesForExport(session)).toEqual(all);
    stream([q2, a2], 3);
    for (const saved of [[q1, a1, q2], [q1, a1, q2, { ...a2, text: "A2 中" }], all]) {
      spy.mockResolvedValueOnce(saved);
      expect(await resolveSessionMessagesForExport(session)).toEqual(all);
    }
    stream([q1, a2], 3);
    expect(await resolveSessionMessagesForExport(session)).toEqual(all);
  } finally {
    spy.mockRestore();
    useChatStore.setState({ sessions: [], bySession: {} });
  }
});

it("refuses to overwrite an earlier turn on repeated identical prompts", async () => {
  const session = makeSession();
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const q1 = msg({ seq: 1, role: "user", text: "继续" });
  const a1 = msg({ seq: 2, role: "assistant", text: "好" });
  const q2 = msg({ seq: 3, role: "user", text: "继续" });
  const a2 = msg({ seq: 4, role: "assistant", text: "好的，第二轮" });
  const q3 = msg({ seq: 5, role: "user", text: "继续" });
  const a3 = msg({ seq: 6, role: "assistant", text: "好的，第三轮" });
  const spy = vi.spyOn(ipc, "loadAllSessionMessages");
  try {
    // Disk has only turn 1 while memory has turn 1 + turn 2; A2 starts with A1.
    spy.mockResolvedValueOnce([q1, a1]);
    useChatStore.setState({
      sessions: [session],
      bySession: { [key]: makeSessionState({ messages: [q1, a1, q2, a2], streaming: true, nextBefore: 1 }) },
    });
    expect(await resolveSessionMessagesForExport(session)).toEqual([q1, a1]);

    // Three repeated prompts where paginated memory starts at turn 2: must not overwrite turn 2.
    const twoTurns = [q1, a1, q2, msg({ seq: 4, role: "assistant", text: "好" })];
    spy.mockResolvedValueOnce(twoTurns);
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, msg({ seq: 4, role: "assistant", text: "好" }), q3, a3],
          streaming: true,
          nextBefore: 3,
        }),
      },
    });
    expect(await resolveSessionMessagesForExport(session)).toEqual(twoTurns);
  } finally {
    spy.mockRestore();
    useChatStore.setState({ sessions: [], bySession: {} });
  }
});

it("merges live tool tails while keeping persisted metadata and refusing result regressions", async () => {
  const session = makeSession();
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const q1 = msg({ seq: 1, role: "user", text: "Old turn" });
  const a1 = msg({ seq: 2, role: "assistant", text: "Old reply" });
  const q2 = msg({ seq: 3, role: "user", text: "Inspect repo" });
  const toolPending = msg({
    seq: 4,
    role: "tool",
    text: "read",
    toolCallId: "call-1",
    path: "src/app.ts",
    args: { path: "src/app.ts" },
    ts: "2026-01-01T00:00:01Z",
  });
  const toolDone = { ...toolPending, ts: null, result: "file contents" };
  const toolNext = msg({
    seq: 5,
    role: "tool",
    text: "bash",
    toolCallId: "call-2",
    args: { cmd: "pnpm test" },
    result: "ok",
  });
  const finalReply = msg({ seq: 6, role: "assistant", text: "All green" });
  const statusNoise = msg({ seq: 7, role: AGENT_STATUS_ROLE, text: "working" });
  const spy = vi.spyOn(ipc, "loadAllSessionMessages");
  try {
    spy.mockResolvedValueOnce([q1, a1, q2, toolPending]);
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, toolDone, statusNoise, toolNext, finalReply],
          streaming: true,
          nextBefore: 3,
        }),
      },
    });
    const merged = await resolveSessionMessagesForExport(session);
    expect(merged.map((m) => [m.role, m.text, m.result ?? null])).toEqual([
      ["user", "Old turn", null],
      ["assistant", "Old reply", null],
      ["user", "Inspect repo", null],
      ["tool", "read", "file contents"],
      ["tool", "bash", "ok"],
      ["assistant", "All green", null],
    ]);
    // Keeps persisted timestamp on the overlapping tool row.
    expect(merged[3].ts).toBe("2026-01-01T00:00:01Z");

    // If disk already has a tool result that live memory lacks, keep the saved snapshot.
    const savedWithResult = [q1, a1, q2, { ...toolPending, result: "saved result" }];
    spy.mockResolvedValueOnce(savedWithResult);
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, toolPending, finalReply],
          streaming: true,
          nextBefore: 3,
        }),
      },
    });
    expect(await resolveSessionMessagesForExport(session)).toEqual(savedWithResult);

    // Trailing compact/resume-nudge user rows and Web-filtered options align on the real user turn.
    const compactCmd = msg({ seq: 8, role: "user", text: "/compact", compactCommandSeq: 8 });
    spy.mockResolvedValueOnce([q1, a1, q2, msg({ seq: 6, role: "assistant", text: "All" }), compactCmd]);
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, toolDone, finalReply],
          streaming: true,
          nextBefore: 3,
        }),
      },
    });
    const webMerged = await resolveSessionMessagesForExport(session, {
      includeTools: false,
      includeThinking: false,
    });
    expect(webMerged.map((m) => [m.role, m.text])).toEqual([
      ["user", "Old turn"],
      ["assistant", "Old reply"],
      ["user", "Inspect repo"],
      ["assistant", "All green"],
    ]);
  } finally {
    spy.mockRestore();
    useChatStore.setState({ sessions: [], bySession: {} });
  }
});

it("refuses persisted local or remote sessions once they vanish from the catalog", async () => {
  const local = makeSession();
  const remote = makeSession({ remote: true, remotePath: "/remote/s.jsonl" });
  const spy = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue([]);
  try {
    useChatStore.setState({ sessions: [], bySession: {} });
    await expect(resolveSessionMessagesForExport(local)).rejects.toThrow();
    await expect(resolveSessionMessagesForExport(remote)).rejects.toThrow();
    expect(spy).not.toHaveBeenCalled();
  } finally {
    spy.mockRestore();
    useChatStore.setState({ sessions: [], bySession: {} });
  }
});

it("cleans automatic bot titles, truncated bot headers and nested contexts without changing custom titles", () => {
  const title = "hi" + buildBotBlock({ name: "bot", botId: "private", body: "instructions" });
  const session = makeSession({ title: title.replace(/\s+/g, " ") });
  const question = msg({ seq: 1, role: "user", text: title });
  const { markdown } = formatSessionMarkdown(session, [question], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS);
  expect(markdown.startsWith("# hi\n")).toBe(true);
  expect(markdown).not.toContain("Bot Id");
  expect(buildExportFilename(session)).toMatch(/^hi-/);
  expect(buildExportFilename({ ...session, customTitle: "My title" })).toMatch(/^My-title-/);
  expect(stripUserEnvelopes("<skill><skill>inner</skill>/secret</skill>hi").text).toBe("hi");

  // Scanner 80-char truncation can cut right inside "## Agent Role and Instructions".
  const prefix = "a".repeat(60);
  for (const cut of [
    `${prefix} ## Agent Role and`,
    `${prefix} ## Agent Role`,
    `${prefix} ## Agent`,
    `${prefix} ## Agent Role and Instruct…`,
  ]) {
    const truncated = makeSession({ title: cut });
    const rendered = formatSessionMarkdown(truncated, [msg({ seq: 1, role: "user", text: "ok" })], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS);
    expect(rendered.markdown.startsWith(`# ${prefix}\n`)).toBe(true);
    expect(buildExportFilename(truncated)).toMatch(new RegExp(`^${prefix}-`));
  }
  // Normal Markdown headings are preserved.
  const regular = makeSession({ title: "Design note ## Appendix" });
  expect(formatSessionMarkdown(regular, [msg({ seq: 1, role: "user", text: "ok" })], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS).markdown).toContain("# Design note ## Appendix\n");
});

it("produces identical Markdown for desktop truncation and host-truncated web payloads", () => {
  const longOutput = "x".repeat(10_025);
  const spacePadded = "a".repeat(9_995) + "     " + "b".repeat(10);
  const longObj = { content: "y".repeat(10_020) };
  const prettyObj = JSON.stringify(longObj, null, 2);
  const desktopMessages = [
    msg({ seq: 1, role: "user", text: "Run build" }),
    msg({ seq: 2, role: "tool", text: "bash", args: longObj, result: longOutput }),
    msg({ seq: 3, role: "tool", text: "read", result: spacePadded }),
    msg({ seq: 4, role: "assistant", text: "Done" }),
  ];
  const webMessages: Message[] = [
    msg({ seq: 1, role: "user", text: "Run build" }),
    {
      ...msg({
        seq: 2,
        role: "tool",
        text: "bash",
        args: prettyObj.slice(0, 10_000),
        result: "x".repeat(10_000),
      }),
      argsOmitted: prettyObj.length - 10_000,
      argsLang: "json",
      resultOmitted: 25,
    },
    {
      ...msg({ seq: 3, role: "tool", text: "read", result: spacePadded.slice(0, 10_000) }),
      resultOmitted: 10,
    },
    msg({ seq: 4, role: "assistant", text: "Done" }),
  ];
  const opts = { includeThinking: false, includeTools: true };
  const fixed = new Date(2026, 0, 2, 3, 4, 5);
  const desktop = formatSessionMarkdown(makeSession(), desktopMessages, opts, LABELS, fixed);
  const web = formatSessionMarkdown(makeSession(), webMessages, opts, LABELS, fixed);
  expect(web).toEqual(desktop);
  expect(web.markdown).toContain("```json\n");
});

it("aligns live tail against host-truncated web tool payloads and re-reads latest store state after IPC", async () => {
  const session = makeSession();
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const q1 = msg({ seq: 1, role: "user", text: "Older" });
  const a1 = msg({ seq: 2, role: "assistant", text: "Earlier reply" });
  const q2 = msg({ seq: 3, role: "user", text: "Analyze huge dump" });
  const hugeArgs = JSON.parse(`{"b":1.0,"10":"ten","2":"two","data":"${"z".repeat(10_030)}"}`) as Record<string, unknown>;
  const prettyArgs = JSON.stringify(hugeArgs, null, 2);
  const hugeResultObj = JSON.parse(`{"tail":"ok","n":0.000001,"2":"second","0":"first","dump":"${"R".repeat(10_040)}"}`) as Record<string, unknown>;
  const prettyResult = JSON.stringify(hugeResultObj, null, 2);
  const savedTruncatedTool: Message = {
    ...msg({
      seq: 4,
      role: "tool",
      text: "inspect",
      path: "dump.json",
      args: prettyArgs.slice(0, 10_000),
      result: prettyResult.slice(0, 10_000),
    }),
    argsOmitted: prettyArgs.length - 10_000,
    argsLang: "json",
    resultOmitted: prettyResult.length - 10_000,
    resultLang: "json",
  };
  const liveFullTool = msg({
    seq: 4,
    role: "tool",
    text: "inspect",
    path: "dump.json",
    args: hugeArgs,
    result: hugeResultObj,
  });
  const initialReply = msg({ seq: 5, role: "assistant", text: "Working" });
  const newerReply = msg({ seq: 5, role: "assistant", text: "Working — finished!" });

  const deferred = Promise.withResolvers<Message[]>();
  const spy = vi.spyOn(ipc, "loadAllSessionMessages").mockReturnValueOnce(deferred.promise);
  try {
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, liveFullTool, initialReply],
          streaming: true,
          nextBefore: 3,
        }),
      },
    });
    const pending = resolveSessionMessagesForExport(session, { includeTools: true, includeThinking: false });
    // Newer streaming delta arrives while loadAllSessionMessages is still in flight.
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, liveFullTool, newerReply],
          streaming: true,
          nextBefore: 3,
        }),
      },
    });
    deferred.resolve([q1, a1, q2, savedTruncatedTool]);
    const merged = await pending;
    expect(merged.map((m) => [m.role, m.text])).toEqual([
      ["user", "Older"],
      ["assistant", "Earlier reply"],
      ["user", "Analyze huge dump"],
      ["tool", "inspect"],
      ["assistant", "Working — finished!"],
    ]);

    // Mid-flight eviction discards stale live tail and returns saved snapshot.
    const evictDeferred = Promise.withResolvers<Message[]>();
    spy.mockReturnValueOnce(evictDeferred.promise);
    const pendingEvict = resolveSessionMessagesForExport(session);
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, newerReply],
          streaming: true,
          historyEvicted: true,
          nextBefore: 3,
        }),
      },
    });
    evictDeferred.resolve([q1, a1, q2]);
    expect(await pendingEvict).toEqual([q1, a1, q2]);

    // Short session (nextBefore === null) that started export while loading still merges live tail once loaded.
    const shortDeferred = Promise.withResolvers<Message[]>();
    spy.mockReturnValueOnce(shortDeferred.promise);
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, initialReply],
          loading: true,
          streaming: true,
          nextBefore: null,
        }),
      },
    });
    const pendingShort = resolveSessionMessagesForExport(session);
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({
          messages: [q2, newerReply],
          loading: false,
          streaming: true,
          nextBefore: null,
        }),
      },
    });
    shortDeferred.resolve([q2, initialReply]);
    expect((await pendingShort).map((m) => [m.role, m.text])).toEqual([
      ["user", "Analyze huge dump"],
      ["assistant", "Working — finished!"],
    ]);

    // Mid-flight catalog removal rejects before returning messages.
    const vanishDeferred = Promise.withResolvers<Message[]>();
    spy.mockReturnValueOnce(vanishDeferred.promise);
    useChatStore.setState({
      sessions: [session],
      bySession: {
        [key]: makeSessionState({ messages: [q2, newerReply], streaming: true, nextBefore: 3 }),
      },
    });
    const pendingVanish = resolveSessionMessagesForExport(session);
    useChatStore.setState({ sessions: [] });
    vanishDeferred.resolve([q1, a1, q2]);
    await expect(pendingVanish).rejects.toThrow();
  } finally {
    spy.mockRestore();
    useChatStore.setState({ sessions: [], bySession: {} });
  }
});

it("preserves heading boundaries, indented code, millisecond timestamps and safe names", async () => {
  const { createElement } = await import("react");
  const { renderToStaticMarkup } = await import("react-dom/server");
  const { default: Markdown } = await import("react-markdown");
  for (const fence of ["~~~", "````"]) {
    const { markdown } = formatSessionMarkdown(makeSession(), [
      msg({ seq: 1, role: "user", text: fence + "js\nfoo", ts: "1700000000000" }),
      msg({ seq: 2, role: "assistant", text: "    code" }),
      msg({ seq: 3, role: "user", text: "    more code" }),
    ], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS);
    const html = renderToStaticMarkup(createElement(Markdown, { children: markdown }));
    expect(html.match(/<h2>/g)).toHaveLength(3);
    expect(html.match(/<pre>/g)).toHaveLength(3);
    expect(html).toContain("2023-11");
  }
  expect(buildExportFilename(makeSession({ title: "CON.txt" }))).toMatch(/^session-/);
});

it("isolates HTML, non-breaking fence suffixes and reference links across messages", async () => {
  const { createElement } = await import("react");
  const { renderToStaticMarkup } = await import("react-dom/server");
  const { default: Markdown } = await import("react-markdown");
  for (const body of ["<!-- open", "<pre>\nopen", "~~~\ncode\n~~~\u00a0\nstill code"]) {
    const { markdown } = formatSessionMarkdown(makeSession(), [
      msg({ seq: 1, role: "user", text: "[first][1]\n\n[1]: https://first.test" }),
      msg({ seq: 2, role: "assistant", text: body }),
      msg({ seq: 3, role: "user", text: "[second][1]\n\n[1]: https://second.test" }),
    ], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS);
    const html = renderToStaticMarkup(createElement(Markdown, { children: markdown }));
    expect(html.match(/<h2>/g)).toHaveLength(3);
    expect(html).toContain('href="https://first.test">first</a>');
    expect(html).toContain('href="https://second.test">second</a>');
    if (body.startsWith("~~~")) expect(html).toContain("still code\n</code>");
  }
});

it("keeps valid list-embedded code fences intact and closes only leaking top-level fences", async () => {
  const { createElement } = await import("react");
  const { renderToStaticMarkup } = await import("react-dom/server");
  const { default: Markdown } = await import("react-markdown");

  const validUnmodified = [
    "- ```bash\n  pnpm test\n  ```",
    "1. ```ts\n   const x = 1;\n   ```",
    "1. ```bash\n   pnpm i\n   ```\n2. ```bash\n   pnpm build\n   ```\n3. ```bash\n   pnpm test\n   ```",
    "- step 1\n  ```bash\n  pnpm test",
    "1. step 1\n   ```bash\n   pnpm test",
    "> ```js\n> const a = 1;",
    "- outer\n  - ```js\n    const a = 1;\n    ```",
    "<pre>\n```ts\nconst x = 1;\n</pre>",
    "<!--\n```ts\nconst draft = 1;\n-->",
    "<div>\n```ts\nconst x = 1;\n</div>",
    "<details>\n<summary>demo</summary>\n```ts\nconst x = 1;\n</details>",
    ">\tquoted line\nlazy continuation\n-\n  ```js",
    "- <div>\n  ```js\n  </div>",
  ];
  for (const body of validUnmodified) {
    // Must not inject a stray top-level fence that swallows subsequent turns.
    expect(closeOpenFence(body)).toBe(body);
    const { markdown } = formatSessionMarkdown(
      makeSession(),
      [
        msg({ seq: 1, role: "assistant", text: body }),
        msg({ seq: 2, role: "user", text: "Follow-up question" }),
        msg({ seq: 3, role: "assistant", text: "Final answer" }),
      ],
      DEFAULT_EXPORT_MARKDOWN_OPTIONS,
      LABELS,
    );
    const html = renderToStaticMarkup(createElement(Markdown, { children: markdown }));
    expect(html.match(/<h2>/g)).toHaveLength(3);
    expect(html).toContain("Follow-up question");
    expect(html).toContain("Final answer");
  }

  // Truly leaking top-level fences (including one opened after exiting a list) are closed.
  const leakingCases = [
    "- item\n  ```js\n  const a = 1;\n```",
    "-\n\n  ```js\n  const x = 1;",
    "  - item\n  ```js\n  const x = 1;",
    "> quote\n```ts\nconst y = 2;",
    "<div>\nhi\n</div>\n\n```ts\nconst x = 1;",
    "<pre>inline</pre>\n```ts\nconst x = 1;",
    "<!-- note -->\n```ts\nconst x = 1;",
  ];
  for (const body of leakingCases) {
    expect(closeOpenFence(body)).not.toBe(body);
    const { markdown } = formatSessionMarkdown(
      makeSession(),
      [
        msg({ seq: 1, role: "user", text: body }),
        msg({ seq: 2, role: "assistant", text: "Subsequent answer" }),
      ],
      DEFAULT_EXPORT_MARKDOWN_OPTIONS,
      LABELS,
    );
    const html = renderToStaticMarkup(createElement(Markdown, { children: markdown }));
    expect(html.match(/<h2>/g)).toHaveLength(2);
    expect(html).toContain("Subsequent answer");
  }

  // Property check: across randomized list/quote/indented/fence combinations,
  // closeOpenFence always preserves subsequent turn headings and never mutates
  // messages whose raw Markdown already preserves them.
  const lineArb = fc.oneof(
    fc.constant("hello world"),
    fc.constant(""),
    fc.constant("```"),
    fc.constant("```js"),
    fc.constant("```js`not-fence"),
    fc.constant("````"),
    fc.constant("~~~"),
    fc.constant("~~~py"),
    fc.constant("  ```"),
    fc.constant("  ```js"),
    fc.constant("   ```"),
    fc.constant("    ```"),
    fc.constant("\t```"),
    fc.constant("- item"),
    fc.constant("- ```js"),
    fc.constant("-"),
    fc.constant("  - item"),
    fc.constant("1. item"),
    fc.constant("1. ```bash"),
    fc.constant("2. ```bash"),
    fc.constant("> quote"),
    fc.constant(">\tquote"),
    fc.constant("> ```js"),
    fc.constant("---"),
    fc.constant("==="),
    fc.constant("# heading"),
    fc.constant("  text"),
    fc.constant("<div>"),
    fc.constant("</div>"),
    fc.constant("<details>"),
    fc.constant("</details>"),
    fc.constant("<pre>x</pre>"),
    fc.constant("<!-- note -->"),
    fc.constant("<pre>\n```js\n</pre>"),
    fc.constant("<!--\n```js\n-->"),
  );
  const render = (body: string) =>
    renderToStaticMarkup(
      createElement(Markdown, {
        children: `# Title\n\n---\n\n## TURN_1\n\n${body}\n\n---\n\n## TURN_2_SENTINEL\n\nReply\n`,
      }),
    );
  fc.assert(
    fc.property(fc.array(lineArb, { minLength: 1, maxLength: 10 }), (lines) => {
      const body = lines.join("\n");
      const fixed = closeOpenFence(body);
      const rawPreserves = render(body).includes("<h2>TURN_2_SENTINEL</h2>");
      const fixedPreserves = render(fixed).includes("<h2>TURN_2_SENTINEL</h2>");
      expect(fixedPreserves).toBe(true);
      if (rawPreserves) expect(fixed).toBe(body);
    }),
    { numRuns: 300 },
  );
});

it("reads only the new remote route after sending and rejects a temporarily hidden remote as a draft", async () => {
  const session = makeSession({ filePath: "", remote: true, remotePath: "/remote/B" });
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const saved = [msg({ seq: 1, role: "user", text: "B" })];
  const load = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(saved);
  const snapshot = makeSessionState({ messages: saved, historySource: session, streaming: true, historyEvicted: true });
  useChatStore.setState({ sessions: [session], bySession: { [key]: snapshot } });
  await expect(resolveSessionMessagesForExport(session)).resolves.toEqual(saved);
  expect(load).toHaveBeenCalledWith(session.engine, session.sessionId, session.workspacePath, "/remote/B", undefined, undefined);
  useChatStore.setState({ sessions: [], hiddenRemoteSessions: [session] });
  try {
    await expect(resolveSessionMessagesForExport({ ...session, remote: false, remotePath: undefined })).rejects.toThrow();
    expect(load).toHaveBeenCalledTimes(1);
  } finally {
    useChatStore.setState({ hiddenRemoteSessions: [] });
  }
});

it("never shares live memory owned by another workspace or remote path", async () => {
  const session = makeSession({ remote: true, remotePath: "/remote/current" });
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const spy = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue([]);
  try {
    for (const historySource of [
      { ...session, workspacePath: "/other" },
      { ...session, remotePath: "/remote/other" },
      { ...session, remote: false },
    ]) {
      useChatStore.setState({
        sessions: [session],
        bySession: {
          [key]: makeSessionState({
            streaming: true,
            historySource,
            messages: [msg({ seq: 1, role: "user", text: "private" })],
          }),
        },
      });
      expect(await resolveSessionMessagesForExport(session)).toEqual([]);
    }
    expect(spy).toHaveBeenCalledTimes(3);
  } finally {
    spy.mockRestore();
    useChatStore.setState({ sessions: [], bySession: {} });
  }
});

describe("export fidelity across messages and transports", () => {
  it("does not join a live result to conflicting arguments or paths under a reused call ID", async () => {
    const session = makeSession();
    const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
    const prompt = msg({ seq: 1, role: "user", text: "Inspect" });
    const call = msg({ seq: 2, role: "tool", text: "read", toolCallId: "one", path: "a", args: { file: "a" } });
    const saved = [prompt, call];
    vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(saved);
    for (const conflict of [{ path: "b" }, { args: { file: "b" } }]) {
      const messages = [prompt, { ...call, ...conflict, result: "unrelated" }];
      useChatStore.setState({ sessions: [session], bySession: {
        [key]: makeSessionState({ historySource: session, messages, streaming: true }),
      } });
      expect(await resolveSessionMessagesForExport(session)).toEqual(saved);
    }
  });

  afterEach(() => {
    platformState.isWeb = false;
    vi.restoreAllMocks();
    useChatStore.setState({ sessions: [], bySession: {} });
  });

  it("keeps a live reply when the web host trims a short tool result", async () => {
    const session = makeSession();
    const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
    const prompt = msg({ seq: 1, role: "user", text: "Q" });
    const tool = msg({ seq: 2, role: "tool", text: "bash", result: "abc\n", toolCallId: "id-1" });
    const live = msg({ seq: 3, role: "assistant", text: "REALTIME_ANSWER" });
    const state = makeSessionState({ historySource: session, messages: [prompt, tool, live], streaming: true });
    useChatStore.setState({ sessions: [session], bySession: { [key]: state } });
    const spy = vi.spyOn(ipc, "loadAllSessionMessages");
    const options = { includeThinking: false, includeTools: true };
    platformState.isWeb = false;
    spy.mockResolvedValueOnce([prompt, tool]);
    const desktop = await resolveSessionMessagesForExport(session, options);
    expect(desktop.map(m => m.text)).toEqual(["Q", "bash", "REALTIME_ANSWER"]);
    const trimmed = [prompt, { ...tool, result: "abc" }];
    spy.mockResolvedValueOnce(trimmed);
    expect(await resolveSessionMessagesForExport(session, options)).toEqual(trimmed);

    // Same value as Rust truncate_export_tool_field returns for "abc\n".
    platformState.isWeb = true;
    spy.mockResolvedValueOnce(trimmed);
    const web = await resolveSessionMessagesForExport(session, options);
    expect(web.map(m => m.text)).toEqual(desktop.map(m => m.text));
    for (const result of ["a bc", "ABC", "abc ", { text: "abc" }]) {
      const mismatched = [prompt, { ...tool, result }];
      spy.mockResolvedValueOnce(mismatched);
      expect(await resolveSessionMessagesForExport(session, options)).toEqual(mismatched);
    }
  });

  function render(markdown: string) {
    return renderToStaticMarkup(createElement(Markdown, {
      children: markdown, remarkPlugins: [remarkGfm, remarkMath],
    }));
  }

  it.each(["alpha", "alpha beta"])("keeps repeated GFM footnotes separate (%s)", note => {
    const first = "first[^1]\n\n[^1]: " + note;
    const second = "second[^1]\n\n[^1]: " + note + "-2";
    expect(render(first)).toContain("data-footnote-ref");
    expect(render(second)).toContain("data-footnote-ref");
    const { markdown } = formatSessionMarkdown(makeSession(), [
      msg({ seq: 1, role: "user", text: first }),
      msg({ seq: 2, role: "assistant", text: second }),
    ], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS);
    const html = render(markdown);
    expect(html.match(/data-footnote-ref=/g) || []).toHaveLength(2);
    expect(html).toContain(note + "-2");
    expect(html.match(/<li id="user-content-fn-/g) || []).toHaveLength(2);
  });

  it("isolates a truncated display math block from later messages", () => {
    const { markdown } = formatSessionMarkdown(makeSession(), [
      msg({ seq: 1, role: "assistant", text: "$$\na = 2" }),
      msg({ seq: 2, role: "user", text: "Q2" }),
      msg({ seq: 3, role: "assistant", text: "A2" }),
    ], DEFAULT_EXPORT_MARKDOWN_OPTIONS, LABELS);
    expect(render(markdown).match(/<h2>/g) || []).toHaveLength(3);
  });

  it("preserves escaped footnote labels, literal examples and complete formulas", () => {
    expect(render(closeOpenFence("[label][a\\[b]\n\n[a\\[b]: /dest", 0))).toContain('href="/dest"');
    const original = "text[^a\\]:b]\n\n[^a\\]:b]: see [x][a]\n\n[a]: https://example.test";
    const html = render(closeOpenFence(original, 0));
    expect(html).toContain("data-footnote-ref");
    expect(html).toContain('href="https://example.test"');
    expect(closeOpenFence("  $$$\nx")).toBe("  $$$\nx\n$$$");
    for (const body of ["$$\nx\n$$", "$$x$$", "~~~\n$$\n[^1]: a\n~~~", "> $$\n> x"]) {
      expect(closeOpenFence(body, 1)).toBe(body);
    }
  });
});

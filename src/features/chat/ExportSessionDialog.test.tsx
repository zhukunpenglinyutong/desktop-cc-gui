import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { ipc, type Message, type SessionMeta } from "@/lib/ipc";
import * as clipboard from "@/lib/clipboard";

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

vi.mock("@/lib/transport", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/transport")>();
  return {
    ...actual,
    get isWeb() {
      return platformState.isWeb;
    },
    invoke: vi.fn(async () => null),
    listen: vi.fn(async () => () => {}),
  };
});

vi.mock("@/features/browser/occlusion", () => ({
  useBrowserOcclusion: () => {},
}));

import { ExportSessionDialog } from "./ExportSessionDialog";
import { EXPORT_MARKDOWN_PREFS_KEY, readExportMarkdownPrefs } from "./export-markdown";
import { sessionKey, useChatStore } from "./store";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

function makeSession(overrides: Partial<SessionMeta> = {}): SessionMeta {
  return {
    engine: "claude",
    sessionId: "sess-1664",
    workspacePath: "/Users/alice/repo",
    filePath: "/Users/alice/.claude/projects/repo/sess-1664.jsonl",
    fileSize: 512,
    fileMtimeMs: 1_700_000_000_000,
    title: "Export test session",
    preview: "hello",
    createdAt: 1_700_000_000_000,
    updatedAt: 1_700_000_000_000,
    messageCount: 2,
    pinned: false,
    customTitle: null,
    ...overrides,
  };
}

const SAMPLE_MESSAGES: Message[] = [
  { seq: 1, role: "user", text: "Write a hello", ts: null },
  { seq: 2, role: "thinking", text: "Thinking step", ts: null },
  { seq: 3, role: "tool", text: "bash", args: { cmd: "echo hi" }, result: "hi", ts: null },
  { seq: 4, role: "assistant", text: "Hello!", ts: null },
];

let container: HTMLDivElement;
let root: Root;

function renderDialog(session: SessionMeta, onClose = vi.fn()) {
  if (!useChatStore.getState().sessions.length) {
    useChatStore.setState({ sessions: [session] });
  }
  act(() => {
    root.render(<ExportSessionDialog session={session} onClose={onClose} />);
  });
  return onClose;
}

function dialogCheckboxes(): HTMLInputElement[] {
  return [...document.body.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
}

function findButton(pattern: RegExp): HTMLButtonElement {
  const btn = [...document.body.querySelectorAll<HTMLButtonElement>("button")].find((node) =>
    pattern.test(node.textContent ?? ""),
  );
  if (!btn) throw new Error(`Button matching ${pattern} not found`);
  return btn;
}

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("ExportSessionDialog", () => {
  beforeEach(() => {
    platformState.isWeb = false;
    window.localStorage.clear();
    useChatStore.setState({ sessions: [], bySession: {}, streamingByKey: {}, active: null });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => {
      root.unmount();
    });
    container.remove();
    vi.restoreAllMocks();
  });

  it.each([true, false])("orders pending writes and suppresses stale fallback (success=%s)", async (success) => {
    const first = Promise.withResolvers<void>();
    const writeText = vi.fn().mockReturnValueOnce(first.promise).mockResolvedValue(undefined);
    const fallback = vi.fn(() => true);
    vi.stubGlobal("navigator", { clipboard: { writeText } });
    const previous = document.execCommand;
    document.execCommand = fallback;
    try {
      vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(SAMPLE_MESSAGES);
      const a = makeSession();
      const b = makeSession({ sessionId: "second-copy" });
      useChatStore.setState({ sessions: [a, b] });
      for (const target of [a, b]) {
        renderDialog(target);
        act(() => { findButton(/复制 Markdown|Copy Markdown/).click(); });
        await flushMicrotasks();
      }
      expect(writeText).toHaveBeenCalledTimes(1);
      await act(async () => { if (success) first.resolve(); else first.reject(new Error("late")); });
      expect(fallback).not.toHaveBeenCalled();
      expect(writeText).toHaveBeenCalledTimes(2);
      expect(writeText.mock.calls[1][0]).toContain("second-copy");
      expect(findButton(/已复制|Copied/)).toBeDefined();
    } finally {
      document.execCommand = previous;
      vi.unstubAllGlobals();
    }
  });

  it("discards the previous target's pending copy and feedback", async () => {
    const deferred = Promise.withResolvers<Message[]>();
    const load = vi.spyOn(ipc, "loadAllSessionMessages").mockReturnValueOnce(deferred.promise);
    const copy = vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
    renderDialog(makeSession());
    act(() => { findButton(/复制 Markdown|Copy Markdown/).click(); });
    const signal = load.mock.calls[0][6];
    expect(signal?.aborted).toBe(false);
    renderDialog({ ...makeSession(), sessionId: "next" });
    expect(signal?.aborted).toBe(true);
    await act(async () => {
      deferred.resolve(SAMPLE_MESSAGES);
      await deferred.promise;
    });
    expect(copy).not.toHaveBeenCalled();
    expect(findButton(/复制 Markdown|Copy Markdown/).disabled).toBe(false);
  });

  it("refuses to copy or save when the session vanishes or its remote source is revoked mid-load", async () => {
    const remote = makeSession({ remote: true, remotePath: "/remote/sess-1664.jsonl" });
    for (const mode of ["copy", "save"] as const) {
      const deferred = Promise.withResolvers<Message[]>();
      vi.spyOn(ipc, "loadAllSessionMessages").mockReturnValueOnce(deferred.promise);
      const copySpy = vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
      const saveSpy = vi.spyOn(ipc, "saveMarkdownExport").mockResolvedValue("/tmp/out.md");
      useChatStore.setState({ sessions: [remote] });
      renderDialog(remote);
      act(() => {
        findButton(mode === "copy" ? /复制 Markdown|Copy Markdown/ : /导出文件|Export file/).click();
      });
      // Session is removed from catalog / remote source revoked before load resolves.
      useChatStore.setState({ sessions: [] });
      await act(async () => {
        deferred.resolve(SAMPLE_MESSAGES);
        await deferred.promise;
      });
      await flushMicrotasks();
      expect(copySpy).not.toHaveBeenCalled();
      expect(saveSpy).not.toHaveBeenCalled();
      expect(document.body.querySelector('[role="alert"]')?.textContent).toMatch(/来源|source/i);
      vi.restoreAllMocks();
    }
  });

  it("locks only during native save and unlocks on cancellation", async () => {
    const session = makeSession();
    useChatStore.setState({ sessions: [session] });
    const save = Promise.withResolvers<string | null>();
    const lock = vi.fn();
    vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(SAMPLE_MESSAGES);
    vi.spyOn(ipc, "saveMarkdownExport").mockReturnValue(save.promise);
    act(() => {
      root.render(<ExportSessionDialog session={session} onSavingChange={lock} onClose={vi.fn()} />);
    });
    act(() => { findButton(/导出文件|Export file/).click(); });
    await flushMicrotasks();
    expect(lock.mock.calls).toEqual([[true]]);
    await act(async () => { save.resolve(null); await save.promise; });
    expect(lock.mock.calls).toEqual([[true], [false]]);
  });

  it("explains OpenCode overflow and never copies a partial result", async () => {
    vi.spyOn(ipc, "loadAllSessionMessages").mockRejectedValue("export_opencode_limit");
    const copy = vi.spyOn(clipboard, "copyText");
    renderDialog({ ...makeSession(), engine: "opencode" });
    act(() => { findButton(/复制 Markdown|Copy Markdown/).click(); });
    await flushMicrotasks();
    expect(document.body.querySelector('[role="alert"]')?.textContent).toMatch(/OpenCode.*512/);
    expect(copy).not.toHaveBeenCalled();
  });

  it("clears copy feedback immediately when the source changes", async () => {
    vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(SAMPLE_MESSAGES);
    vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
    renderDialog(makeSession());
    act(() => { findButton(/复制 Markdown|Copy Markdown/).click(); });
    await flushMicrotasks();
    expect(findButton(/已复制|Copied/)).toBeDefined();
    renderDialog({ ...makeSession(), workspacePath: "/other" });
    expect(findButton(/复制 Markdown|Copy Markdown/).disabled).toBe(false);
  });

  it("discloses remote caching and retained options, and never writes an incomplete export", async () => {
    const remote = makeSession({ remote: true, remotePath: "/remote/session.jsonl" });
    const load = vi.spyOn(ipc, "loadAllSessionMessages").mockRejectedValue(new Error("export_incomplete"));
    const copy = vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
    const save = vi.spyOn(ipc, "saveMarkdownExport").mockResolvedValue(null);
    renderDialog(remote);
    expect(document.body.textContent).toMatch(/缓存到本机|cached locally/);
    act(() => { for (const box of dialogCheckboxes()) box.click(); });
    expect(document.body.textContent).toMatch(/包含思考内容|Includes reasoning/);
    expect(document.body.textContent).toMatch(/折叠不会隐藏|even when collapsed/);
    expect(load).not.toHaveBeenCalled();
    for (const action of [/复制 Markdown|Copy Markdown/, /导出文件|Export file/]) {
      act(() => { findButton(action).click(); });
      await flushMicrotasks();
      expect(document.querySelector('[role="alert"]')?.textContent).toMatch(/不完整|incomplete/);
    }
    expect(load).toHaveBeenCalledTimes(2);
    expect(copy).not.toHaveBeenCalled();
    expect(save).not.toHaveBeenCalled();
  });

  it("passes the selected options to a single Web snapshot read", async () => {
    platformState.isWeb = true;
    const load = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(SAMPLE_MESSAGES);
    vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
    renderDialog(makeSession());
    act(() => { dialogCheckboxes()[0].click(); });
    act(() => { findButton(/复制 Markdown|Copy Markdown/).click(); });
    await flushMicrotasks();
    expect(load).toHaveBeenCalledTimes(1);
    expect(load.mock.calls[0][4]).toEqual({ includeTools: false, includeThinking: true });
  });

  it("defaults thinking and tools to unchecked, remembers selections, and copies Markdown", async () => {
    const session = makeSession();
    vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(SAMPLE_MESSAGES);
    const copySpy = vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
    const onClose = renderDialog(session);

    const checkboxes = dialogCheckboxes();
    expect(checkboxes).toHaveLength(2);
    expect(checkboxes[0].checked).toBe(false);
    expect(checkboxes[1].checked).toBe(false);

    act(() => {
      checkboxes[0].click();
    });
    expect(readExportMarkdownPrefs()).toEqual({ includeThinking: true, includeTools: false });

    const copyBtn = findButton(/复制 Markdown|Copy Markdown/);
    act(() => {
      copyBtn.click();
    });
    await flushMicrotasks();

    expect(copySpy).toHaveBeenCalledTimes(1);
    const copiedMarkdown = copySpy.mock.calls[0][0];
    expect(copiedMarkdown).toContain("Thinking step");
    expect(copiedMarkdown).not.toContain("echo hi");
    expect(copiedMarkdown).toContain("Hello!");
    expect(onClose).not.toHaveBeenCalled();
  });

  it("exports file and closes on save, stays open on cancel, and shows inline error on failure", async () => {
    const session = makeSession();
    vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(SAMPLE_MESSAGES);
    const saveSpy = vi
      .spyOn(ipc, "saveMarkdownExport")
      .mockResolvedValueOnce(null)
      .mockRejectedValueOnce(new Error("disk full"))
      .mockResolvedValueOnce("/Users/alice/Desktop/out.md");
    const onClose = renderDialog(session);

    const exportBtn = findButton(/导出文件|Export file/);

    // Cancel save dialog -> modal stays open, no error
    act(() => {
      exportBtn.click();
    });
    await flushMicrotasks();
    expect(saveSpy).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();
    expect(document.body.querySelector('[role="alert"]')).toBeNull();

    // Save error -> inline alert, modal stays open for retry
    act(() => {
      exportBtn.click();
    });
    await flushMicrotasks();
    expect(document.body.querySelector('[role="alert"]')?.textContent).toContain("disk full");
    expect(onClose).not.toHaveBeenCalled();

    // Retry succeeds -> modal closes
    act(() => {
      exportBtn.click();
    });
    await flushMicrotasks();
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("does not trigger native save dialog if unmounted while loading messages", async () => {
    const session = makeSession();
    const deferred = Promise.withResolvers<Message[]>();
    vi.spyOn(ipc, "loadAllSessionMessages").mockReturnValueOnce(deferred.promise);
    const saveSpy = vi.spyOn(ipc, "saveMarkdownExport").mockResolvedValue("/tmp/a.md");

    renderDialog(session);
    const exportBtn = findButton(/导出文件|Export file/);
    act(() => {
      exportBtn.click();
    });

    act(() => {
      root.unmount();
    });
    await act(async () => {
      deferred.resolve(SAMPLE_MESSAGES);
      await deferred.promise;
    });

    expect(saveSpy).not.toHaveBeenCalled();
  });

  it("shows streaming notice when either streamingByKey or bySession.streaming is active", () => {
    const session = makeSession();
    const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
    useChatStore.setState({
      bySession: {
        [key]: {
          messages: [],
          subagentHistory: [],
          loading: false,
          streaming: true,
          turnStartedAt: null,
          error: null,
          nextBefore: null,
          usage: null,
          turnUsage: null,
          retry: null,
          queue: [],
          compaction: null,
          interrupted: false,
          planReviewResume: null,
        },
      },
    });

    renderDialog(session);
    expect(document.body.textContent).toMatch(/当前会话正在回复中|currently replying/);
  });

  it("does not show streaming notice for an idle session sharing sessionId with a streaming sibling workspace", () => {
    const activeLocal = makeSession({ workspacePath: "/ws1" });
    const idleRemote = makeSession({
      workspacePath: "/ws2",
      filePath: "",
      remote: true,
      remotePath: "/home/dev/.claude/projects/repo/sess-1664.jsonl",
    });
    const key = sessionKey(activeLocal.engine, activeLocal.sessionId, activeLocal.workspacePath);
    useChatStore.setState({
      sessions: [activeLocal, idleRemote],
      streamingByKey: { [key]: true },
      bySession: {
        [key]: {
          historySource: { workspacePath: "/ws1", remote: false, filePath: activeLocal.filePath },
          messages: [],
          subagentHistory: [],
          loading: false,
          streaming: true,
          turnStartedAt: null,
          error: null,
          nextBefore: null,
          usage: null,
          turnUsage: null,
          retry: null,
          queue: [],
          compaction: null,
          interrupted: false,
          planReviewResume: null,
        },
      },
    });

    renderDialog(idleRemote);
    expect(document.body.textContent).not.toMatch(/当前会话正在回复中|currently replying/);
  });

  it("shows inline error when session has no exportable messages or copy fails", async () => {
    const session = makeSession();
    vi.spyOn(ipc, "loadAllSessionMessages")
      .mockResolvedValueOnce([{ seq: 1, role: "thinking", text: "hidden", ts: null }])
      .mockResolvedValueOnce(SAMPLE_MESSAGES);
    const saveSpy = vi.spyOn(ipc, "saveMarkdownExport");
    vi.spyOn(clipboard, "copyText").mockResolvedValue(false);

    renderDialog(session);

    act(() => {
      findButton(/导出文件|Export file/).click();
    });
    await flushMicrotasks();
    expect(saveSpy).not.toHaveBeenCalled();
    expect(document.body.querySelector('[role="alert"]')?.textContent).toMatch(
      /暂无可导出|no conversation content/i,
    );

    act(() => {
      findButton(/复制 Markdown|Copy Markdown/).click();
    });
    await flushMicrotasks();
    expect(document.body.querySelector('[role="alert"]')?.textContent).toMatch(
      /复制失败|Failed to copy/i,
    );
  });

  it("resets copied feedback on option change and after 1500ms timer", async () => {
    vi.useFakeTimers();
    try {
      const session = makeSession();
      vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(SAMPLE_MESSAGES);
      vi.spyOn(clipboard, "copyText").mockResolvedValue(true);

      renderDialog(session);

      act(() => {
        findButton(/复制 Markdown|Copy Markdown/).click();
      });
      await flushMicrotasks();
      expect(findButton(/已复制|Copied/)).toBeDefined();

      // Toggling an option immediately clears "Copied"
      act(() => {
        dialogCheckboxes()[0].click();
      });
      expect(findButton(/复制 Markdown|Copy Markdown/)).toBeDefined();

      // Copying again resets automatically after 1500ms
      act(() => {
        findButton(/复制 Markdown|Copy Markdown/).click();
      });
      await flushMicrotasks();
      expect(findButton(/已复制|Copied/)).toBeDefined();

      act(() => {
        vi.advanceTimersByTime(1500);
      });
      expect(findButton(/复制 Markdown|Copy Markdown/)).toBeDefined();
    } finally {
      vi.useRealTimers();
    }
  });

  it("locks Cancel while native save dialog is open and unlocks once it resolves", async () => {
    const session = makeSession();
    vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(SAMPLE_MESSAGES);
    const saveDeferred = Promise.withResolvers<string | null>();
    vi.spyOn(ipc, "saveMarkdownExport").mockReturnValueOnce(saveDeferred.promise);
    const onClose = renderDialog(session);

    act(() => {
      findButton(/导出文件|Export file/).click();
    });
    await flushMicrotasks();

    const cancelBtn = findButton(/取消|Cancel/);
    expect(cancelBtn.disabled).toBe(true);
    act(() => {
      cancelBtn.click();
    });
    expect(onClose).not.toHaveBeenCalled();

    await act(async () => {
      saveDeferred.resolve(null);
      await saveDeferred.promise;
    });
    expect(cancelBtn.disabled).toBe(false);
    expect(onClose).not.toHaveBeenCalled();
  });

  it("restores previously saved checkbox preferences on reopen", () => {
    window.localStorage.setItem(
      EXPORT_MARKDOWN_PREFS_KEY,
      JSON.stringify({ includeThinking: false, includeTools: true }),
    );
    renderDialog(makeSession());
    const checkboxes = dialogCheckboxes();
    expect(checkboxes[0].checked).toBe(false);
    expect(checkboxes[1].checked).toBe(true);
  });
});

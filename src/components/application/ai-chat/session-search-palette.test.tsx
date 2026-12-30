import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { SessionSearchPalette } from "./session-search-palette";
import { formatSearchDuration } from "./session-search-format";
import type { AiChatRepo } from "./sidebar-types";
import { ipc, type MessageSearchHit, type MessageSearchPage } from "@/lib/ipc";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, opts?: unknown) => (opts ? `${key}:${JSON.stringify(opts)}` : key),
  }),
}));
vi.mock("@/lib/ipc", () => ({
  ipc: { searchMessages: vi.fn() },
}));
// time.ts (relativeTime for content-hit rows) pulls in the real i18n
// instance, which cannot initialize under jsdom.
vi.mock("@/lib/i18n", () => ({ default: { t: (key: string) => key } }));

function contentHit(overrides: Partial<MessageSearchHit>): MessageSearchHit {
  return {
    engine: "claude",
    sessionId: "s-1",
    workspacePath: "/ws",
    workspaceName: "desktop-cc-gui",
    title: "内容命中",
    customTitle: null,
    updatedAt: null,
    role: "assistant",
    snippet: [
      { text: "…前缀 ", marked: false },
      { text: "命中词", marked: true },
      { text: " 后缀…", marked: false },
    ],
    ...overrides,
  };
}
/** A full search page with only the fields under test overridden. */
function page(overrides: Partial<MessageSearchPage>): MessageSearchPage {
  return {
    hits: [],
    hasMore: false,
    pending: 0,
    elapsedUs: 0,
    totalMessages: 0,
    ...overrides,
  };
}
// jsdom implements <dialog> but not its modal methods; the palette drives
// showModal()/close() to keep the element in sync with React state.
if (typeof HTMLDialogElement.prototype.showModal !== "function") {
  HTMLDialogElement.prototype.showModal = function showModal(this: HTMLDialogElement) {
    this.open = true;
  };
  HTMLDialogElement.prototype.close = function close(this: HTMLDialogElement) {
    this.open = false;
  };
}

const repos: AiChatRepo[] = [
  {
    id: "ws-a",
    label: "desktop-cc-gui",
    threads: [
      { id: "t-1", label: "修复登录闪退", time: "1h" },
      { id: "t-2", label: "侧边栏搜索弹窗", time: "2h" },
    ],
  },
  {
    id: "ws-b",
    label: "vscode-cc-gui",
    threads: [{ id: "t-3", label: "发布流水线", time: "3h" }],
  },
];

let node: HTMLDivElement;
let root: Root;

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.mocked(ipc.searchMessages).mockReset();
  vi.mocked(ipc.searchMessages).mockResolvedValue(page({}));
  node = document.createElement("div");
  document.body.append(node);
  root = createRoot(node);
});

afterEach(async () => {
  await act(async () => root.unmount());
  node.remove();
});

function options(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>("dialog [role='option']")];
}

/** The 标题 / 内容 lane-filter chip (addressed by its i18n key). */
function chip(key: string): HTMLButtonElement {
  const el = [...document.querySelectorAll<HTMLButtonElement>("dialog button")].find(
    (b) => b.textContent === key,
  );
  if (!el) throw new Error(`no chip ${key}`);
  return el;
}

/** The content-lane stats strip between the search box and the results. */
function searchStats(): HTMLElement | null {
  return document.querySelector("dialog [role='status']");
}

async function render(open: boolean, onThreadSelect = vi.fn(), repoList = repos) {
  const props = { open, repos: repoList, onClose: vi.fn(), onThreadSelect };
  await act(async () => {
    root.render(<SessionSearchPalette {...props} />);
  });
  return props;
}

async function type(value: string) {
  const input = document.querySelector<HTMLInputElement>("dialog input");
  if (!input) throw new Error("no palette input");
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

it("leaves the closed catalog untouched and formats fresh timestamps on reopening", async () => {
  let reads = 0;
  const updatedAt = Date.now() - 120_000;
  const rows = [{ ...repos[0], get threads() {
    reads++;
    return [{ id: "recent", label: "Recent", time: updatedAt }];
  } }];
  await render(false, vi.fn(), rows);
  expect(reads).toBe(0);
  await render(true, vi.fn(), rows);
  expect(options()[0].textContent).toContain("Recenttime.minutes");
  await type("missing");
  await render(false);
  reads = 0;
  await render(false, vi.fn(), rows);
  expect(reads).toBe(0);
  const clock = vi.spyOn(Date, "now").mockReturnValue(updatedAt + 3_600_000);
  try {
    await render(true, vi.fn(), rows);
    expect(options()[0].textContent).toContain("Recenttime.hours");
  } finally {
    clock.mockRestore();
  }
});

it("updates both open search lanes on one clock without rerunning the search", async () => {
  const now = new Date(2026, 11, 27, 16, 57).getTime();
  vi.useFakeTimers({ now });
  try {
    const rows = [{ ...repos[0], threads: [{ id: "recent", label: "Recent title", time: now }] }];
    vi.mocked(ipc.searchMessages).mockResolvedValue(
      page({ hits: [contentHit({ title: "Another hit", updatedAt: now + 60_000 })] }),
    );
    await render(true, vi.fn(), rows);
    await type("Recent");
    await act(async () => { vi.advanceTimersByTime(350); });
    expect(options()[0].textContent).toContain("time.now");
    expect(options()[1].textContent).toContain("16:58");
    expect(vi.getTimerCount()).toBe(1);
    await act(async () => { vi.advanceTimersByTime(59_650); });
    expect(options()[0].textContent).toContain("time.minutes");
    expect(options()[1].textContent).toContain("time.now");
    expect(ipc.searchMessages).toHaveBeenCalledTimes(1);
    await render(false, vi.fn(), rows);
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    await act(async () => root.render(null));
    vi.useRealTimers();
  }
});

it("lists sessions newest-first on open and jumps on click", async () => {
  const { onThreadSelect, onClose } = await render(true);
  expect(options().map((el) => el.textContent)).toEqual([
    "修复登录闪退1hdesktop-cc-gui",
    "侧边栏搜索弹窗2hdesktop-cc-gui",
    "发布流水线3hvscode-cc-gui",
  ]);

  await act(async () => options()[1].click());
  expect(onThreadSelect).toHaveBeenCalledWith("t-2");
  expect(onClose).toHaveBeenCalled();
});

it("filters by session title, not by unrelated content", async () => {
  await render(true);
  await type("流水线");
  expect(options().map((el) => el.textContent)).toEqual(["发布流水线3hvscode-cc-gui"]);

  await type("不存在的会话");
  expect(options()).toEqual([]);
});

it("matches a workspace name by surfacing its sessions", async () => {
  await render(true);
  await type("vscode");
  expect(options().map((el) => el.textContent)).toEqual(["发布流水线3hvscode-cc-gui"]);
});

it("Enter selects the active row and Escape closes", async () => {
  const { onThreadSelect, onClose } = await render(true);
  await type("闪退");
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", cancelable: true }));
  });
  expect(onThreadSelect).toHaveBeenCalledWith("t-1");

  await act(async () => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", cancelable: true }));
  });
  expect(onClose).toHaveBeenCalled();
});
it("无标题的内容命中显示本地化名称，点击仍使用完整会话 ID", async () => {
  vi.useFakeTimers();
  try {
    const sessionId = "01a2682f-ce41";
    vi.mocked(ipc.searchMessages).mockResolvedValue(
      page({ hits: [contentHit({ sessionId, title: " ", customTitle: " " })] }),
    );
    const { onThreadSelect } = await render(true);
    await type("命中词");
    await act(async () => { vi.advanceTimersByTime(350); });
    const [row] = options();
    expect(row.textContent).toContain("chat.untitledSession");
    await act(async () => row.click());
    expect(onThreadSelect).toHaveBeenCalledWith(`claude/${sessionId}`);
  } finally {
    vi.useRealTimers();
  }
});

it("shows debounced message-content hits with highlighted snippets", async () => {
  vi.useFakeTimers();
  try {
    vi.mocked(ipc.searchMessages).mockResolvedValue(
      page({ hits: [contentHit({ sessionId: "s-9", title: "版本记录" })] }),
    );
    const { onThreadSelect } = await render(true);
    await type("已生成");
    // Debounce: nothing fires before the 300ms pause.
    expect(ipc.searchMessages).not.toHaveBeenCalled();
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(ipc.searchMessages).toHaveBeenCalledWith("已生成", 20, 0);

    const rows = options();
    expect(rows).toHaveLength(1);
    expect(rows[0].textContent).toContain("版本记录");
    expect(rows[0].querySelector("mark")?.textContent).toBe("命中词");

    await act(async () => rows[0].click());
    expect(onThreadSelect).toHaveBeenCalledWith("claude/s-9");
  } finally {
    vi.useRealTimers();
  }
});
it("shows the remaining-index count while the indexer has pending sessions", async () => {
  vi.useFakeTimers();
  try {
    vi.mocked(ipc.searchMessages).mockResolvedValue(page({ pending: 3 }));
    await render(true);
    await type("关键词检索");
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    const status = document.querySelector("dialog [aria-live='polite']");
    expect(status?.textContent).toBe('chat.searchIndexing:{"count":3}');
  } finally {
    vi.useRealTimers();
  }
});

it("shows the content query's speed and corpus in a stats strip", async () => {
  vi.useFakeTimers();
  try {
    vi.mocked(ipc.searchMessages).mockResolvedValue(
      page({ elapsedUs: 4280, totalMessages: 123_456 }),
    );
    await render(true);
    await type("关键词检索");
    // Debounce window: the strip reports a running search, not a stale
    // number from the previous query.
    expect(searchStats()?.textContent).toBe("chat.searchStatsLoading");
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(searchStats()?.textContent).toBe(
      'chat.searchStats:{"time":"4.3 ms","total":"123,456"}',
    );

    // Turning the content lane off takes the strip with it.
    await act(async () => chip("chat.searchScopeContent").click());
    expect(searchStats()).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it("reports a failed content query instead of quoting stale stats", async () => {
  vi.useFakeTimers();
  try {
    vi.mocked(ipc.searchMessages).mockRejectedValue(new Error("boom"));
    await render(true);
    await type("关键词检索");
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(searchStats()?.textContent).toBe("chat.searchStatsFailed");
  } finally {
    vi.useRealTimers();
  }
});

it("formats the stats duration from microseconds", () => {
  expect(formatSearchDuration(0)).toBe("0 ms");
  expect(formatSearchDuration(420)).toBe("0.4 ms");
  expect(formatSearchDuration(4_280)).toBe("4.3 ms");
  expect(formatSearchDuration(42_000)).toBe("42 ms");
  expect(formatSearchDuration(1_420_000)).toBe("1.42 s");
});

it("filter chips narrow the title and content lanes inclusively", async () => {
  vi.useFakeTimers();
  try {
    vi.mocked(ipc.searchMessages).mockResolvedValue(
      page({ hits: [contentHit({ sessionId: "s-9", title: "版本记录" })] }),
    );
    await render(true);
    // Both chips pressed by default: title row first, then the content hit.
    await type("流水线");
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    const both = options().map((el) => el.textContent);
    expect(both[0]).toBe("发布流水线3hvscode-cc-gui");
    expect(both[1]).toContain("版本记录");
    expect(both).toHaveLength(2);

    // Content off: title rows only, and the FTS query is never fired.
    await act(async () => chip("chat.searchScopeContent").click());
    expect(options().map((el) => el.textContent)).toEqual(["发布流水线3hvscode-cc-gui"]);
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(ipc.searchMessages).toHaveBeenCalledTimes(1);

    // Un-pressing the last pressed chip flips both back on (and refetches).
    await act(async () => chip("chat.searchScopeTitle").click());
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(options()).toHaveLength(2);
    expect(ipc.searchMessages).toHaveBeenCalledTimes(2);
  } finally {
    vi.useRealTimers();
  }
});

it("content-only reveals a hit for a session whose title row is hidden", async () => {
  vi.useFakeTimers();
  try {
    const titled = [
      {
        id: "ws-a",
        label: "desktop-cc-gui",
        threads: [{ id: "claude/s-1", label: "版本记录会话", time: "1h" }],
      },
    ];
    vi.mocked(ipc.searchMessages).mockResolvedValue(
      page({ hits: [contentHit({ sessionId: "s-1", title: "版本记录会话" })] }),
    );
    await render(true, vi.fn(), titled);
    await type("版本记录");
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    // Both lanes on: the session shows once, as its title row.
    expect(options().map((el) => el.textContent)).toEqual(["版本记录会话1hdesktop-cc-gui"]);

    // With the title lane hidden there is no row to de-duplicate against, so
    // the same session's body hit is listed.
    await act(async () => chip("chat.searchScopeTitle").click());
    const rows = options();
    expect(rows).toHaveLength(1);
    expect(rows[0].textContent).toContain("版本记录会话");
    expect(rows[0].querySelector("mark")?.textContent).toBe("命中词");
  } finally {
    vi.useRealTimers();
  }
});

it("suspends the stored lane filter while the chips are hidden", async () => {
  await render(true);
  await type("闪退");
  await act(async () => chip("chat.searchScopeTitle").click());
  expect(chip("chat.searchScopeTitle").getAttribute("aria-pressed")).toBe("false");
  expect(options()).toEqual([]);

  // One char: the chips disappear, so the filter must not blank the list.
  await type("闪");
  expect(document.querySelector("dialog [aria-pressed]")).toBeNull();
  expect(options().map((el) => el.textContent)).toEqual(["修复登录闪退1hdesktop-cc-gui"]);
});

it("resets the lane filters on the next open", async () => {
  await render(true);
  await type("闪退");
  await act(async () => chip("chat.searchScopeTitle").click());
  expect(chip("chat.searchScopeTitle").getAttribute("aria-pressed")).toBe("false");

  await act(async () => {
    root.render(<SessionSearchPalette open={false} repos={repos} onClose={vi.fn()} />);
  });
  await act(async () => {
    root.render(<SessionSearchPalette open repos={repos} onClose={vi.fn()} />);
  });
  await type("闪退");
  expect(chip("chat.searchScopeTitle").getAttribute("aria-pressed")).toBe("true");
  expect(chip("chat.searchScopeContent").getAttribute("aria-pressed")).toBe("true");
});

it("drops a stale content response that lands after a newer one", async () => {
  vi.useFakeTimers();
  try {
    let resolveFirst!: (page: MessageSearchPage) => void;
    const first = new Promise<MessageSearchPage>((resolve) => {
      resolveFirst = resolve;
    });
    vi.mocked(ipc.searchMessages)
      .mockImplementationOnce(() => first)
      .mockResolvedValue(
        page({ hits: [contentHit({ sessionId: "s-new", title: "新查询结果" })] }),
      );
    await render(true);
    await type("查询一");
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    await type("查询二二");
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(options()[0]?.textContent).toContain("新查询结果");

    // The first request resolves late; its hits must not overwrite.
    await act(async () => {
      resolveFirst(
        page({ hits: [contentHit({ sessionId: "s-old", title: "旧查询结果" })] }),
      );
    });
    expect(options()).toHaveLength(1);
    expect(options()[0].textContent).toContain("新查询结果");
    expect(options()[0].textContent).not.toContain("旧查询结果");
  } finally {
    vi.useRealTimers();
  }
});

it("keeps the first result selectable after ArrowDown during a pending content search", async () => {
  vi.useFakeTimers();
  try {
    const pending = Promise.withResolvers<MessageSearchPage>();
    vi.mocked(ipc.searchMessages).mockReturnValueOnce(pending.promise);
    const { onThreadSelect, onClose } = await render(true);
    await type("正文命中");
    await act(async () => { vi.advanceTimersByTime(350); });
    expect(options()).toHaveLength(0);
    await act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown" })); });
    await act(async () => { pending.resolve(page({ hits: [contentHit({})] })); });
    expect(options()[0]?.getAttribute("aria-selected")).toBe("true");

    await act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" })); });
    expect(onThreadSelect).toHaveBeenCalledWith("claude/s-1");
    expect(onClose).toHaveBeenCalledTimes(1);
  } finally {
    vi.useRealTimers();
  }
});

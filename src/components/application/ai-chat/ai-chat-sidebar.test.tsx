import { KEY, repo, node, root, remount, rowFor, render, threadRow } from "./ai-chat-sidebar-fixture";
import { act } from "react";
import { expect, it, vi } from "vitest";
import { AiChatSidebar } from "./ai-chat-sidebar";
import type { AiChatRepo } from "./ai-chat-sidebar";
import * as remoteControl from "@/hooks/use-remote-control";
import i18n from "@/lib/i18n";

// Remote-control status and settings subscriptions must not open a WebBridge
// socket while the test counts sidebar clock timers.
vi.mock("@/lib/transport", async (original) => ({
  ...(await original<typeof import("@/lib/transport")>()),
  invoke: vi.fn(async () => false),
  listen: vi.fn(async () => () => {}),
}));

it("updates idle thread times across minute boundaries and a clock rollback without a catalog refresh", async () => {
  // The sidebar's WebSocket connection timeout is independent of the relative-time clock.
  vi.spyOn(remoteControl, "useRemoteControl").mockReturnValue(false);
  const now = new Date(2026, 11, 27, 16, 57, 39).getTime();
  vi.useFakeTimers({ now });
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  try {
    const threads = [
      { id: "codex/a", label: "Recent", time: now - 59_000 },
      { id: "codex/b", label: "Older", time: now - 3_598_000 },
      { id: "codex/c", label: "Fixed", time: "1h" },
    ];
    await render([{ ...repo("ws", true), threads }]);
    expect(threadRow("Recent").textContent).toBe("Recent刚刚");
    expect(threadRow("Older").textContent).toBe("Older59分钟");
    await act(async () => { vi.advanceTimersByTime(1_000); });
    expect(threadRow("Recent").textContent).toBe("Recent1分钟");
    await act(async () => { vi.advanceTimersByTime(1_000); });
    expect(threadRow("Older").textContent).toBe("Older1小时");

    hidden.mockReturnValue(true);
    act(() => { document.dispatchEvent(new Event("visibilitychange")); });
    expect(vi.getTimerCount()).toBe(0);
    vi.setSystemTime(now - 4 * 3_600_000);
    hidden.mockReturnValue(false);
    act(() => { document.dispatchEvent(new Event("visibilitychange")); });
    expect(threadRow("Recent").textContent).toBe("Recent16:56");
    vi.setSystemTime(now + 2 * 3_600_000);
    act(() => { window.dispatchEvent(new Event("focus")); });
    expect(threadRow("Recent").textContent).toBe("Recent2小时");
    expect(threadRow("Fixed").textContent).toBe("Fixed1h");
  } finally {
    await act(async () => root.render(null));
    hidden.mockRestore();
    vi.useRealTimers();
  }
});

it("switches a future date to local time at midnight and resumes relative time when due", async () => {
  vi.useFakeTimers({ now: new Date(2026, 11, 27, 23, 59, 59) });
  const later = new Date(2026, 11, 28, 0, 5);
  const row = { id: "codex/future", label: "Future", time: later.getTime() };
  try {
    await render([{ ...repo("ws", true), threads: [row] }]);
    expect(threadRow("Future").textContent).toBe("Future" + later.toLocaleDateString());
    act(() => { vi.advanceTimersByTime(1_000); });
    expect(threadRow("Future").textContent).toBe("Future00:05");
    act(() => { vi.advanceTimersByTime(5 * 60_000); });
    expect(threadRow("Future").textContent).toBe("Future刚刚");
    act(() => { vi.advanceTimersByTime(60_000); });
    expect(threadRow("Future").textContent).toBe("Future1分钟");
  } finally {
    await act(async () => root.render(null));
    vi.useRealTimers();
  }
});

it("workspace / archived tabs filter only the middle list and expose count and keyboard selection", async () => {
  const workspaces = [repo("workspace-a", true), repo("workspace-b")];
  const archived = [{ id: "old-a", label: "old-a", threads: [] }];
  await act(async () => {
    root.render(<AiChatSidebar repos={workspaces} archivedRepos={archived} />);
  });

  const workspacesTab = node.querySelector<HTMLButtonElement>('#sidebar-workspaces-tab');
  const archivedTab = node.querySelector<HTMLButtonElement>('#sidebar-archived-tab');
  if (!workspacesTab || !archivedTab) throw new Error("workspace/archive tabs not rendered");
  expect(workspacesTab.getAttribute("role")).toBe("tab");
  expect(workspacesTab.getAttribute("aria-selected")).toBe("true");
  expect(archivedTab.getAttribute("aria-selected")).toBe("false");
  expect(workspacesTab.getAttribute("aria-controls")).toBe("sidebar-workspaces-panel");

  expect(archivedTab.textContent).toBe("chat.archivedWorkspaces 1");
  expect(archivedTab.querySelector("[aria-label='1']")).toBeNull();

  const workspacePanel = node.querySelector<HTMLElement>("#sidebar-workspaces-panel");
  const archivedPanel = node.querySelector<HTMLElement>("#sidebar-archived-panel");
  if (!workspacePanel || !archivedPanel) throw new Error("tab panels missing");
  workspacePanel.scrollTop = 24;
  await act(async () => workspacePanel.dispatchEvent(new Event("scroll")));

  await act(async () => archivedTab.click());
  expect(archivedTab.getAttribute("aria-selected")).toBe("true");
  expect(workspacePanel.getAttribute("aria-hidden")).toBe("true");
  expect(node.textContent).toContain("old-a");
  archivedPanel.scrollTop = 12;
  await act(async () => archivedPanel.dispatchEvent(new Event("scroll")));
  expect(archivedPanel.scrollTop).toBe(12);

  await act(async () => workspacesTab.click());
  expect(workspacesTab.getAttribute("aria-selected")).toBe("true");
  expect(node.querySelector('[data-workspace-id="workspace-a"]')).toBeTruthy();
  expect(archivedTab.getAttribute("aria-selected")).toBe("false");
  expect(workspacePanel.scrollTop).toBe(24);
  const workspaceArrow = new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true });
  await act(async () => workspacesTab.dispatchEvent(workspaceArrow));
  expect(archivedTab.getAttribute("aria-selected")).toBe("true");
  expect(document.activeElement).toBe(archivedTab);
  const archiveArrow = new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true });
  await act(async () => archivedTab.dispatchEvent(archiveArrow));
  expect(workspacesTab.getAttribute("aria-selected")).toBe("true");
  expect(document.activeElement).toBe(workspacesTab);
});
it("adds bottom scroll safety to the V1 middle scroll container", async () => {
  await act(async () => {
    root.render(<AiChatSidebar repos={[{ id: "parent", label: "parent", defaultOpen: true, threads: [], worktrees: [{ id: "parent::final", label: "final-worktree", defaultOpen: true, threads: [{ id: "final-thread", label: "final child thread", time: "" }], worktree: { branch: "pr-1865-fix" } }] }]} archivedRepos={[{ id: "archived", label: "archived", threads: [] }]} />);
  });
  const tabPanel = node.querySelector<HTMLElement>('[role="tabpanel"]');
  if (!tabPanel) throw new Error("sidebar tabpanel scroll container missing");
  expect(tabPanel.className).toContain("pb-12");
  expect(tabPanel.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
  const archivedTab = node.querySelector<HTMLButtonElement>('#sidebar-archived-tab');
  if (!archivedTab) throw new Error("archive tab missing");
  expect(archivedTab.textContent).toBe("chat.archivedWorkspaces 1");
});

it("real Chinese and English archive translations include the count once", async () => {
  await i18n.changeLanguage("zh");
  expect(i18n.t("chat.archivedWorkspaces", { count: 2 })).toBe("已归档 (2)");
  await i18n.changeLanguage("en");
  expect(i18n.t("chat.archivedWorkspaces", { count: 2 })).toBe("Archived (2)");
  await i18n.changeLanguage("zh");
});

it("flat workspace lists remain an ungrouped workspace drop target", async () => {
  await render([repo("flat-a"), repo("flat-b")]);
  expect(node.querySelector('[data-workspace-drop-target=""]')).toBeTruthy();
});

it("the visible workspace header accepts ungrouping when every workspace is grouped", async () => {
  const grouped = repo("grouped");
  await act(async () => root.render(<AiChatSidebar repos={[grouped]} sections={[{ id: "g", name: "Group", repos: [grouped] }]} />));
  const header = node.querySelector<HTMLButtonElement>('#sidebar-workspaces-tab');
  expect(header?.getAttribute("data-workspace-drop-target")).toBe("");
  expect(node.querySelectorAll('[data-workspace-drop-target=""]')).toHaveLength(1);
});

it("remembers which workspaces the user expanded", async () => {
  // The bug: expansion lived in component state, so every restart reopened
  // only the first workspace and the user's tree shape was lost.
  await render([repo("a"), repo("b"), repo("c")]);
  expect(rowFor("b").getAttribute("aria-expanded")).toBe("false");

  await act(async () => rowFor("b").click());

  expect(rowFor("b").getAttribute("aria-expanded")).toBe("true");
  expect(JSON.parse(localStorage.getItem(KEY) ?? "[]")).toContain("b");

  // Remount: the freshly mounted sidebar must restore the same shape.
  await act(async () => root.unmount());
  remount();
  await render([repo("a"), repo("b"), repo("c")]);
  expect(rowFor("b").getAttribute("aria-expanded")).toBe("true");
  // Untouched rows keep the built-in default (only the first opens).
  expect(rowFor("c").getAttribute("aria-expanded")).toBe("false");
});

it("active draft 新对话会展开其所在的折叠工作区", async () => {
  localStorage.setItem(KEY, JSON.stringify([]));
  await act(async () => {
    root.render(
      <AiChatSidebar
        activeThreadId="new:codex:/ws/b"
        repos={[
          repo("a", true),
          {
            id: "b",
            label: "b",
            threads: [
              {
                id: "new:codex:/ws/b",
                label: "新对话",
                time: "",
                isDraft: true,
              },
            ],
          },
        ]}
      />,
    );
  });
  expect(rowFor("b").getAttribute("aria-expanded")).toBe("true");
  expect(JSON.parse(localStorage.getItem(KEY) ?? "[]")).toContain("b");

  await act(async () => rowFor("b").click());
  expect(rowFor("b").getAttribute("aria-expanded")).toBe("false");
  expect(JSON.parse(localStorage.getItem(KEY) ?? "[]")).not.toContain("b");
});

it("remembers collapses too, and the default never overrides a stored set", async () => {
  await render([repo("a", true), repo("b")]);
  expect(rowFor("a").getAttribute("aria-expanded")).toBe("true");

  await act(async () => rowFor("a").click());
  expect(JSON.parse(localStorage.getItem(KEY) ?? "[]")).not.toContain("a");

  await act(async () => root.unmount());
  remount();
  // defaultOpen would open "a" again, but the user's choice wins.
  await render([repo("a", true), repo("b")]);
  expect(rowFor("a").getAttribute("aria-expanded")).toBe("false");
});

function namedThreadCount(): number {
  return [...node.querySelectorAll("button")].filter((el) =>
    /^对话\d+$/.test((el.textContent ?? "").replace(/\s+/g, "")),
  ).length;
}

it("展开只显示 threadLimit 条,收起再展开不会保留加载更多", async () => {
  const threads = Array.from({ length: 12 }, (_, index) => ({
    id: `codex/s-${index}`,
    label: `对话${index}`,
    time: "1m",
  }));
  await act(async () => {
    root.render(
      <AiChatSidebar
        activeThreadId="codex/s-10"
        repos={[{ id: "a", label: "a", defaultOpen: true, threadLimit: 5, threads }]}
      />,
    );
  });
  expect(namedThreadCount()).toBe(5);

  const more = [...node.querySelectorAll("button")].find((el) =>
    el.textContent?.includes("chat.showMoreSessions"),
  );
  if (!more) throw new Error("no load-more row");
  await act(async () => more.click());
  expect(namedThreadCount()).toBe(12);

  await act(async () => rowFor("a").click());
  await act(async () => rowFor("a").click());
  expect(namedThreadCount()).toBe(5);
});

it("收起会话列表时裁切高度而不做透明度淡出", async () => {
  const threads = Array.from({ length: 3 }, (_, index) => ({
    id: `codex/s-${index}`,
    label: `对话${index}`,
    time: "1m",
  }));
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[{ id: "a", label: "a", defaultOpen: true, threads }]}
      />,
    );
  });
  expect(namedThreadCount()).toBe(3);

  await act(async () => rowFor("a").click());

  const panel = [...node.querySelectorAll<HTMLElement>("[aria-hidden]")].find((el) =>
    (el.getAttribute("class") ?? "").includes("transition-[height]"),
  );
  if (!panel) throw new Error("no collapse panel");
  expect(panel.className).toContain("transition-[height]");
  expect(panel.className).not.toMatch(/opacity-0/);
  expect(panel.querySelector(".min-h-0.min-w-0")).toBeTruthy();
  // Still in the DOM so the height can clip shut; the next workspace must
  // not see a faded copy of these rows.
  expect(namedThreadCount()).toBe(3);
});

it("left rail restores only its own initial page and Load more still works", async () => {
  const onSelect = vi.fn();
  const scrollIntoView = vi.fn();
  const scrollDescriptor = Object.getOwnPropertyDescriptor(Element.prototype, "scrollIntoView");
  Element.prototype.scrollIntoView = scrollIntoView;
  const threads = (prefix: string) => Array.from({ length: 120 }, (_, index) => ({
    id: `codex/${prefix}-${index}`, label: `${prefix}-${index}`, time: "1m",
  }));
  try {
    await act(async () => root.render(<AiChatSidebar
      repos={[
        { id: "a", label: "a", defaultOpen: true, threadLimit: 5, threads: threads("A") },
        { id: "b", label: "b", defaultOpen: true, threadLimit: 5, threads: threads("B") },
      ]}
      onThreadSelect={onSelect}
    />));
    const list = (label: string) => rowFor(label).parentElement!.parentElement!;
    const more = (label: string) => [...list(label).querySelectorAll("button")]
      .find((button) => button.textContent === "chat.showMoreSessions")!;
    const rowCount = (label: string, prefix: string) => [...list(label).querySelectorAll("button")]
      .filter((button) => new RegExp(`^${prefix}-\\d+$`).test(button.textContent ?? "")).length;
    expect(node.querySelector('[aria-label="chat.collapseLoadedSessions"]')).toBeNull();
    await act(async () => more("a").click());
    await act(async () => more("b").click());
    expect(rowCount("a", "A")).toBe(55);
    expect(rowCount("b", "B")).toBe(55);
    await act(async () => more("a").click());
    expect(rowCount("a", "A")).toBe(120);
    const rail = list("a").querySelector<HTMLButtonElement>('[aria-label="chat.collapseLoadedSessions"]')!;
    rail.focus();
    await act(async () => rail.click());
    expect(rowCount("a", "A")).toBe(5);
    expect(rowCount("b", "B")).toBe(55);
    expect(rowFor("a").getAttribute("aria-expanded")).toBe("true");
    expect(document.activeElement).toBe(more("a"));
    expect(scrollIntoView).toHaveBeenCalledWith({ block: "nearest", behavior: "instant" });
    expect(onSelect).not.toHaveBeenCalled();
    await act(async () => more("a").click());
    expect(rowCount("a", "A")).toBe(55);
  } finally {
    if (scrollDescriptor) Object.defineProperty(Element.prototype, "scrollIntoView", scrollDescriptor);
    else Reflect.deleteProperty(Element.prototype, "scrollIntoView");
  }
});

const FILTER_KEY = "ccgui-next.sidebarEngineFilter:v2";

function mixedRepos(): AiChatRepo[] {
  return [
    {
      id: "a",
      label: "a",
      defaultOpen: true,
      threads: [
        { id: "claude/c1", label: "c1", engine: "claude", time: "" },
        { id: "codex/x1", label: "x1", engine: "codex", time: "" },
      ],
    },
    {
      id: "b",
      label: "b",
      defaultOpen: true,
      threads: [{ id: "codex/x2", label: "x2", engine: "codex", time: "" }],
    },
  ];
}

/** Thread row label span (its title is the label, plus a hint when kept). */
function threadLabel(label: string): HTMLElement | null {
  return [...node.querySelectorAll<HTMLElement>("span[title]")].find(
    (el) => el.textContent === label,
  ) ?? null;
}

/** The workspace row's trailing count chip. */
function countFor(label: string): string {
  const row = rowFor(label).parentElement!;
  return row.lastElementChild?.textContent ?? "";
}

it("filters sessions by engine across workspaces from the header menu", async () => {
  await render(mixedRepos());
  const trigger = node.querySelector<HTMLElement>('[aria-label="chat.engineFilter"]');
  expect(trigger).not.toBeNull();
  await act(async () => trigger!.click());

  const claudeRow = [...document.querySelectorAll<HTMLElement>("button[aria-pressed]")].find(
    (el) => el.ariaLabel === "Claude Code" && el.textContent === "Claude",
  );
  const only = [...claudeRow!.parentElement!.querySelectorAll("button")].find(
    (el) => el.textContent === "chat.engineFilterOnly",
  );
  await act(async () => only!.click());

  expect(threadLabel("c1")).not.toBeNull();
  expect(threadLabel("x1")).toBeNull();
  expect(threadLabel("x2")).toBeNull();
  // Matched / total, and the workspace with no match stays listed with a hint.
  expect(countFor("a")).toBe("1/2");
  expect(countFor("b")).toBe("0/1");
  expect(node.textContent).toContain("chat.engineFilterNoMatch");
  expect(JSON.parse(localStorage.getItem(FILTER_KEY) ?? "{}").hidden).toEqual(["codex"]);
  expect(claudeRow!.getAttribute("aria-disabled")).toBe("true");
  await act(async () => claudeRow!.click());
  expect(threadLabel("c1")).not.toBeNull();
  const all = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
    .find(button => button.textContent === "chat.engineFilterAll")!;
  await act(async () => {
    all.focus();
    all.click();
  });
  // The transient "All" button is gone. Escape must still reach the menu
  // before React Aria's next animation frame.
  expect(all.isConnected).toBe(false);
  expect(document.activeElement?.closest('[role="dialog"]')).not.toBeNull();
  expect(threadLabel("x1")).not.toBeNull();
  expect(threadLabel("x2")).not.toBeNull();
  expect(JSON.parse(localStorage.getItem(FILTER_KEY) ?? "{}").hidden).toEqual([]);
});

it("offers no 'Only' on a hidden engine whose sessions are all gone", async () => {
  // "Only" there would un-hide an engine with nothing to show and leave every
  // listed engine unchecked.
  localStorage.setItem(FILTER_KEY, JSON.stringify({ hidden: ["kimi"], grouped: false }));
  await render(mixedRepos());
  await act(async () =>
    node.querySelector<HTMLElement>('[aria-label^="chat.engineFilter"]')!.click(),
  );
  const kimiRow = [...document.querySelectorAll<HTMLElement>("button[aria-pressed]")].find(
    (el) => el.ariaLabel === "Kimi CLI" && el.textContent === "Kimi",
  );
  expect(kimiRow).toBeDefined();
  const onlyIn = (row: HTMLElement) =>
    [...row.parentElement!.querySelectorAll("button")].some(
      (el) => el.textContent === "chat.engineFilterOnly",
    );
  expect(onlyIn(kimiRow!)).toBe(false);
  const claudeRow = [...document.querySelectorAll<HTMLElement>("button[aria-pressed]")].find(
    (el) => el.ariaLabel === "Claude Code" && el.textContent === "Claude",
  );
  expect(onlyIn(claudeRow!)).toBe(true);
});

it("keeps the open session visible when the filter excludes it", async () => {
  localStorage.setItem(FILTER_KEY, JSON.stringify({ hidden: ["codex"], grouped: false }));
  await act(async () => {
    root.render(<AiChatSidebar repos={mixedRepos()} activeThreadId="codex/x1" />);
  });
  const kept = threadLabel("x1");
  expect(kept).not.toBeNull();
  expect(kept!.title).toContain("chat.engineFilterKeptActive");
  expect(threadLabel("x2")).toBeNull();
});

it("groups each workspace's sessions by engine in grouped layout", async () => {
  localStorage.setItem(FILTER_KEY, JSON.stringify({ hidden: [], grouped: true }));
  await render(mixedRepos());
  const groupHeaders = [...node.querySelectorAll<HTMLElement>("button[aria-expanded]")]
    .map((el) => el.textContent ?? "")
    .filter((text) => text.startsWith("Claude Code") || text.startsWith("Codex CLI"));
  // a: Claude + Codex groups, b: Codex group.
  expect(groupHeaders).toEqual(["Claude Code1", "Codex CLI1", "Codex CLI1"]);
  expect(threadLabel("c1")).not.toBeNull();
  expect(threadLabel("x2")).not.toBeNull();
});

it("pages each engine group on its own so older engines still get a group", async () => {
  // The bug: grouping ran on the first page only, so three newer Claude
  // sessions filled the limit and the Codex group did not exist at all.
  localStorage.setItem(FILTER_KEY, JSON.stringify({ hidden: [], grouped: true }));
  await render([
    {
      id: "a",
      label: "a",
      defaultOpen: true,
      threadLimit: 2,
      threads: [
        { id: "claude/c1", label: "c1", engine: "claude", time: "" },
        { id: "claude/c2", label: "c2", engine: "claude", time: "" },
        { id: "claude/c3", label: "c3", engine: "claude", time: "" },
        { id: "codex/x1", label: "x1", engine: "codex", time: "" },
      ],
    },
  ]);
  const groupHeaders = [...node.querySelectorAll<HTMLElement>("button[aria-expanded]")]
    .map((el) => el.textContent ?? "")
    .filter((text) => text.startsWith("Claude Code") || text.startsWith("Codex CLI"));
  expect(groupHeaders).toEqual(["Claude Code3", "Codex CLI1"]);
  expect(threadLabel("c2")).not.toBeNull();
  expect(threadLabel("c3")).toBeNull();
  expect(threadLabel("x1")).not.toBeNull();
  expect(node.textContent).toContain("chat.showMoreSessions");
});

async function openOptions() {
  const trigger = node.querySelector<HTMLElement>('[aria-label="chat.engineFilter"]');
  expect(trigger).not.toBeNull();
  await act(async () => trigger!.click());
  return document.querySelector<HTMLElement>('[role="dialog"]')!;
}

async function chooseOption(key: string) {
  const option = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
    .find(button => button.textContent === key);
  expect(option, key).toBeDefined();
  await act(async () => option!.click());
}

it("keeps both sorting controls available for one engine without redundant filter rows", async () => {
  await render([
    { id: "a", label: "a", threads: [{ id: "claude/c1", label: "c1", engine: "claude", time: "" }] },
  ]);
  const dialog = await openOptions();
  expect(dialog.querySelectorAll('[role="group"]')).toHaveLength(2);
  expect(dialog.textContent).not.toContain("Claude");
  expect(dialog.textContent).not.toContain("chat.sessionLayoutMixed");
  await chooseOption("chat.sessionSortCreated");
  await chooseOption("chat.sessionSortAsc");
  expect(JSON.parse(localStorage.getItem(FILTER_KEY)!)).toMatchObject({ sortBy: "createdAt", direction: "asc" });
});

it("allows exiting grouped mode with one engine and does not reopen a dismissed menu", async () => {
  localStorage.setItem(FILTER_KEY, JSON.stringify({ hidden: [], grouped: true }));
  const single: AiChatRepo[] = [
    { id: "a", label: "a", threads: [{ id: "claude/c1", label: "c1", engine: "claude", time: "" }] },
  ];
  await render(single);
  const dialog = await openOptions();
  await chooseOption("chat.sessionLayoutMixed");
  expect(dialog.textContent).not.toContain("chat.sessionLayoutMixed");
  expect(dialog.textContent).toContain("chat.sessionSortCreated");
  await act(async () => dialog.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
  await render(mixedRepos());
  expect(node.querySelector('[aria-label="chat.engineFilter"]')).not.toBeNull();
  expect(document.querySelector('[role="dialog"]')).toBeNull();
});

it("applies independent sort choices across workspaces before paging and restores them on remount", async () => {
  const repos = ["a", "b"].map(id => ({
    ...repo(id, true), threadLimit: 2,
    threads: [
      { id: id + "1", label: id + "1", engine: "claude", time: 60, createdAt: 10 },
      { id: id + "2", label: id + "2", engine: "codex", time: 50, createdAt: 20 },
      { id: id + "3", label: id + "3", engine: "claude", time: 40, createdAt: 30 },
    ],
  }));
  const labels = () => [...node.querySelectorAll("button span[title]")].map(el => el.textContent)
    .filter(text => /^[ab]\d$/.test(text ?? ""));
  await render(repos);
  expect(labels()).toEqual(["a1", "a2", "b1", "b2"]);
  const dialog = await openOptions();
  expect([...dialog.querySelectorAll('[role="group"]')].map(el => el.ariaLabel))
    .toEqual(["chat.sessionSort", "chat.sessionDirection", "chat.engineFilterTitle", "chat.sessionLayout"]);
  await chooseOption("chat.sessionSortCreated");
  expect(labels()).toEqual(["a3", "a2", "b3", "b2"]);
  await chooseOption("chat.sessionSortAsc");
  expect(labels()).toEqual(["a1", "a2", "b1", "b2"]);
  await chooseOption("chat.sessionSortUpdated");
  expect(labels()).toEqual(["a3", "a2", "b3", "b2"]);
  await chooseOption("chat.sessionLayoutGrouped");
  expect(labels()).toEqual(["a3", "a1", "a2", "b3", "b1", "b2"]);
  await act(async () => root.unmount());
  remount();
  await render(repos);
  expect(labels()).toEqual(["a3", "a1", "a2", "b3", "b1", "b2"]);
  const restored = await openOptions();
  expect([...restored.querySelectorAll('[aria-pressed="true"]')].map(el => el.textContent))
    .toEqual(["chat.sessionSortUpdated", "chat.sessionSortAsc", "Claude", "Codex", "chat.sessionLayoutGrouped"]);
});

it("switches today's creation clock to its date at midnight without a rescan", async () => {
  vi.spyOn(remoteControl, "useRemoteControl").mockReturnValue(false);
  const now = new Date(2026, 10, 9, 23, 59, 59).getTime();
  vi.useFakeTimers({ now });
  vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  localStorage.setItem(FILTER_KEY, JSON.stringify({ sortBy: "createdAt" }));
  try {
    await render([{ ...repo("ws", true), threads: [
      { id: "codex/a", label: "Meeting", time: now, createdAt: now - 3600_000 },
    ] }]);
    expect(threadRow("Meeting").textContent).toBe("Meeting22:59");
    expect(threadLabel("Meeting")?.title).toContain("chat.sessionSortUpdated");
    expect(threadLabel("Meeting")?.title).toContain("chat.sessionSortCreated");
    await act(async () => { vi.advanceTimersByTime(1000); });
    expect(threadRow("Meeting").textContent).toBe("Meeting11/09");
  } finally {
    vi.useRealTimers();
  }
});

it("keeps a workspace lit when only its worktrees have matching sessions", async () => {
  localStorage.setItem(FILTER_KEY, JSON.stringify({ hidden: ["codex"], grouped: false }));
  await render([
    {
      id: "parent-ws",
      label: "parent-ws",
      threads: [{ id: "codex/x1", label: "x1", engine: "codex", time: "" }],
      worktrees: [
        {
          id: "child-wt",
          label: "child-wt",
          worktree: { branch: "child-wt" },
          threads: [{ id: "claude/c1", label: "c1", engine: "claude", time: "" }],
        },
      ],
    },
  ]);
  const label = [...rowFor("parent-ws").querySelectorAll("span")].find(
    (el) => el.textContent === "parent-ws",
  );
  expect(label!.className).not.toContain("opacity-50");
});

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { sessionMenuRegistry, workspaceMenuRegistry } from "@ccgui/plugin-sdk";
import type { SessionMeta } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { useWorktreeStore } from "@/features/worktree/store";
import { AiChatSidebar } from "./ai-chat-sidebar";
import type { AiChatRepo } from "./ai-chat-sidebar";
import i18n from "@/lib/i18n";
import { ipc, type WorktreeInfo, type Workspace } from "@/lib/ipc";

// jsdom 没有 Tauri 宿主，真实 isWeb 为 true；默认沿用它，单个用例再切到桌面端。
const platform = vi.hoisted(() => ({ isWeb: true }));
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  get isWeb() {
    return platform.isWeb;
  },
}));

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string, values?: Record<string, unknown>) => {
    if (key === "chat.archivedWorkspaces" || key === "worktree.groupLabel") return `${key} ${String(values?.count ?? "{{count}}")}`;
    return key.replace(/\{\{(\w+)\}\}/g, (_, name: string) => String(values?.[name] ?? `{{${name}}}`));
  } }),
  // The palette's content-hit rows format relative time via the real i18n
  // instance (time.ts), which initializes i18next with this plugin.
  initReactI18next: { type: "3rdParty", init: () => {} },
}));

const KEY = "ccgui-next.sidebarExpandedWorkspaces:v1";

function repo(id: string, defaultOpen = false): AiChatRepo {
  return { id, label: id, defaultOpen, threads: [] };
}

let node: HTMLDivElement;
let root: Root;

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  useChatStore.setState({ workspaces: [], archivedWorkspaces: [], sessions: [], actionError: null });
  useWorktreeStore.setState({ collapsedGroups: {} });
  localStorage.clear();
  node = document.createElement("div");
  document.body.append(node);
  root = createRoot(node);
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.restoreAllMocks();
  node.remove();
});

/** The row body is the toggle button carrying aria-expanded + the label. */
function rowFor(label: string): HTMLElement {
  const rows = [...node.querySelectorAll<HTMLElement>("button[aria-expanded]")];
  const match = rows.find((el) => el.textContent?.includes(label));
  if (!match) throw new Error(`no header row for ${label}`);
  return match;
}

async function render(repos: AiChatRepo[]) {
  await act(async () => {
    root.render(<AiChatSidebar repos={repos} />);
  });
}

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
  root = createRoot(node);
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
  root = createRoot(node);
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
/** The session row whose label is inside it (the hover-action div wrapping
 *  the row button). */
function threadRow(label: string): HTMLElement {
  const body = [...node.querySelectorAll<HTMLElement>("button")].find((el) =>
    el.textContent?.includes(label),
  );
  const row = body?.closest("div");
  if (!row) throw new Error(`no thread row for ${label}`);
  return row;
}

/** The portaled context menu lives on document.body, outside the render node. */
function openMenu(): HTMLElement {
  const menu = document.body.querySelector<HTMLElement>("[role='menu']");
  if (!menu) throw new Error("no context menu open");
  return menu;
}

function menuItem(menu: HTMLElement, label: string): HTMLElement {
  const item = [...menu.querySelectorAll<HTMLElement>("[role='menuitem']")].find((el) =>
    el.textContent?.includes(label),
  );
  if (!item) throw new Error(`no menu item ${label}`);
  return item;
}

async function rightClick(row: HTMLElement) {
  await act(async () => {
    row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 10, clientY: 10 }));
  });
}

it("limits the thread hover and selected fill to the selectable button", async () => {
  const onSelect = vi.fn();
  const onThreadAction = vi.fn();
  const repos = [{
    id: "a",
    label: "a",
    defaultOpen: true,
    threads: [{ id: "codex/target", label: "目标会话", time: "刚刚" }],
  }];

  await act(async () => root.render(
    <AiChatSidebar repos={repos} onThreadSelect={onSelect} onThreadAction={onThreadAction} />,
  ));
  let row = threadRow("目标会话");
  let sessionButton = [...row.querySelectorAll("button")].find((button) =>
    button.textContent?.includes("目标会话"),
  );
  expect(sessionButton).toBeDefined();
  expect(row.className).toContain("group");
  expect(row.className).not.toMatch(/cursor-pointer|bg-background-secondary-hover/);
  expect(sessionButton!.className).toContain("hover:bg-background-secondary-hover");
  expect(sessionButton!.className).toContain("py-[5px]");
  expect(row.querySelector('[aria-label="chat.pin"]')?.parentElement?.className)
    .toContain("group-hover:inline-flex");
  expect([...row.querySelectorAll("span")].some((span) =>
    span.className.includes("group-hover:hidden"),
  )).toBe(true);

  await act(async () => row.click());
  expect(onSelect).not.toHaveBeenCalled();
  await act(async () => sessionButton!.click());
  expect(onSelect).toHaveBeenCalledWith("codex/target");

  await act(async () => root.render(
    <AiChatSidebar
      repos={repos}
      activeThreadId="codex/target"
      onThreadSelect={onSelect}
      onThreadAction={onThreadAction}
    />,
  ));
  row = threadRow("目标会话");
  sessionButton = [...row.querySelectorAll("button")].find((button) =>
    button.textContent?.includes("目标会话"),
  );
  expect(sessionButton?.getAttribute("aria-current")).toBe("page");
  expect(sessionButton?.className).toContain("bg-background-secondary-hover");
  expect(row.className).not.toContain("bg-background-secondary-hover");
});

it("renders a retrying streaming thread with a static status dot", async () => {
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[{
          id: "a",
          label: "a",
          defaultOpen: true,
          threads: [{
            id: "omp/retry-1",
            label: "重试会话",
            time: "刚刚",
            streaming: true,
            retrying: true,
          }],
        }]}
      />,
    );
  });

  const dot = threadRow("重试会话").querySelector(".sidebar-thread-status");
  expect(dot?.classList.contains("sidebar-thread-status-retrying")).toBe(true);
});

it("keeps hover actions to pin / rename / delete (archive is context-menu only)", async () => {
  const onThreadAction = vi.fn();
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[
          {
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [{ id: "claude/hover-1", label: "悬浮操作", time: "刚刚" }],
          },
        ]}
        onThreadAction={onThreadAction}
      />,
    );
  });

  const actionLabels = [...threadRow("悬浮操作").querySelectorAll("button[aria-label]")].map(
    (button) => button.getAttribute("aria-label"),
  );
  expect(actionLabels).toEqual(["chat.pin", "chat.renameSession", "chat.deleteSession"]);

  await rightClick(threadRow("悬浮操作"));
  const menu = openMenu();
  await act(async () => menuItem(menu, "chat.archiveSession").click());
  expect(onThreadAction).toHaveBeenCalledWith("claude/hover-1", "archive");
});

it.each([false, true])("explains why a compressed Codex session is read-only (remote=%s)", async (remote) => {
  const onThreadAction = vi.fn();
  useChatStore.setState({ sessions: [{
    sessionId: "compressed", engine: "codex", remote,
    filePath: remote ? "" : "/sessions/one.jsonl.zst",
    remotePath: remote ? "/archived_sessions/one.jsonl.zst" : undefined,
  } as SessionMeta] });
  await act(async () => root.render(
    <AiChatSidebar
      repos={[{ id: "a", label: "a", defaultOpen: true, threads: [{ id: "codex/compressed", label: "compressed session", time: "1m" }] }]}
      onThreadAction={onThreadAction}
    />,
  ));
  await rightClick(threadRow("compressed session"));
  const edit = menuItem(openMenu(), "chat.editSession") as HTMLButtonElement;
  expect(edit.disabled).toBe(true);
  expect(edit.title).toBe("chat.sessionEditCompressed");
  await act(async () => edit.click());
  expect(onThreadAction).not.toHaveBeenCalled();
});

it("hides agy editing but keeps Refresh rendering actionable", async () => {
  const onThreadAction = vi.fn();
  await act(async () => root.render(
    <AiChatSidebar
      repos={[{ id: "a", label: "a", defaultOpen: true, threads: [{ id: "agy/one", label: "agy session", time: "1m" }] }]}
      onThreadAction={onThreadAction}
    />,
  ));
  await rightClick(threadRow("agy session"));
  const menu = openMenu();
  expect(menu.textContent).not.toContain("chat.editSession");
  await act(async () => menuItem(menu, "chat.refreshSessionRendering").click());
  expect(onThreadAction).toHaveBeenCalledWith("agy/one", "refresh");
});

it("opens the thread context menu on right-click and dispatches its entries", async () => {
  const onThreadAction = vi.fn();
  const onCopyThreadId = vi.fn();
  const thread = { id: "claude/12345678-abcd-4000-9000-123456789abc", label: "整理发布脚本", time: "1分钟" };
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[{ id: "a", label: "a", defaultOpen: true, threads: [thread] }]}
        onThreadAction={onThreadAction}
        onCopyThreadId={onCopyThreadId}
      />,
    );
  });

  await rightClick(threadRow("整理发布脚本"));
  let menu = openMenu();
  await act(async () => menuItem(menu, "chat.renameSession").click());
  expect(onThreadAction).toHaveBeenCalledWith("claude/12345678-abcd-4000-9000-123456789abc", "rename");
  expect(document.body.querySelector("[role='menu']")).toBeNull();

  await rightClick(threadRow("整理发布脚本"));
  menu = openMenu();
  await act(async () => menuItem(menu, "chat.copySessionId").click());
  expect(onCopyThreadId).toHaveBeenCalledWith("claude/12345678-abcd-4000-9000-123456789abc");

  await rightClick(threadRow("整理发布脚本"));
  menu = openMenu();
  expect(menuItem(menu, "chat.copyClaudeResume").title).toBe("chat.copyClaudeResumeHint");
  await act(async () => menuItem(menu, "chat.copyClaudeResume").click());
  expect(onThreadAction).toHaveBeenCalledWith(thread.id, "copyClaudeResume");

  await rightClick(threadRow("整理发布脚本"));
  menu = openMenu();
  await act(async () => menuItem(menu, "chat.copySessionPath").click());
  expect(onThreadAction).toHaveBeenCalledWith("claude/12345678-abcd-4000-9000-123456789abc", "copyPath");

  await rightClick(threadRow("整理发布脚本"));
  menu = openMenu();
  await act(async () => menuItem(menu, "chat.archiveSession").click());
  expect(onThreadAction).toHaveBeenCalledWith("claude/12345678-abcd-4000-9000-123456789abc", "archive");

  await rightClick(threadRow("整理发布脚本"));
  menu = openMenu();
  await act(async () => menuItem(menu, "chat.deleteSession").click());
  expect(onThreadAction).toHaveBeenCalledWith("claude/12345678-abcd-4000-9000-123456789abc", "delete");
});

it("「打开文件路径」只在桌面端出现：web 访问会在宿主机上开文件管理器", async () => {
  const onThreadAction = vi.fn();
  // Codex IDs are UUIDs too, so only the engine check can hide the Claude command.
  const codexId = "codex/019a0000-0000-7000-8000-000000000001";
  const repos = [{ id: "a", label: "a", defaultOpen: true, threads: [{ id: codexId, label: "定位会话", time: "1m" }] }];
  await act(async () => root.render(<AiChatSidebar repos={repos} onThreadAction={onThreadAction} />));
  await rightClick(threadRow("定位会话"));
  expect(openMenu().textContent).not.toContain("chat.copyClaudeResume");
  expect(openMenu().textContent).not.toContain("chat.revealSessionFile");
  expect(openMenu().textContent).toContain("chat.copySessionPath");
  await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));

  platform.isWeb = false;
  try {
    await rightClick(threadRow("定位会话"));
    await act(async () => menuItem(openMenu(), "chat.revealSessionFile").click());
    expect(onThreadAction).toHaveBeenCalledWith(codexId, "reveal");
  } finally {
    platform.isWeb = true;
  }
});

it("renders plugin session-menu items and dispatches the parsed target", async () => {
  const run = vi.fn();
  const dispose = sessionMenuRegistry.register({
    id: "plugin:auto-title:rename",
    label: () => "AI Rename",
    run,
  });
  try {
    const thread = { id: "omp/sid-42", label: "拖入分组", time: "1分钟" };
    await act(async () => {
      root.render(
        <AiChatSidebar
          repos={[{ id: "a", label: "a", defaultOpen: true, threads: [thread] }]}
          onThreadAction={vi.fn()}
        />,
      );
    });

    await rightClick(threadRow("拖入分组"));
    const menu = openMenu();
    await act(async () => menuItem(menu, "AI Rename").click());
    expect(run).toHaveBeenCalledWith({ engine: "omp", sessionId: "sid-42" });
    expect(document.body.querySelector("[role='menu']")).toBeNull();
  } finally {
    dispose();
  }
});

it("renders plugin workspace-menu items for the right-clicked workspace", async () => {
  const onSelect = vi.fn();
  const dispose = workspaceMenuRegistry.register({
    id: "plugin:client-context-bridge:toggle",
    label: ({ workspaceId }) => ({
      text: "CCB",
      status: { text: workspaceId === "b" ? "Disabled" : "Enabled", tone: "muted" },
    }),
    visible: ({ workspaceId }) => workspaceId === "b",
    onSelect,
  });
  try {
    await render([
      repo("a", true),
      repo("b"),
    ]);
    await rightClick(rowFor("b"));
    const menu = openMenu();
    expect(menuItem(menu, "CCB").textContent).toContain("Disabled");
    await act(async () => menuItem(menu, "CCB").click());
    expect(onSelect).toHaveBeenCalledWith({ workspaceId: "b", archived: false });
  } finally {
    // Disposal re-renders the still-mounted sidebar (useSyncExternalStore).
    await act(async () => dispose());
  }
});

it("只有置顶回调时仍可打开工作区右键菜单", async () => {
  useChatStore.setState({ workspaces: [{ id: "a", path: "/ws/a", name: "a", lastOpenedAt: null, sortOrder: 0, groupId: null, pinned: false }] });
  const onSetWorkspacePinned = vi.fn();
  await act(async () => root.render(<AiChatSidebar repos={[repo("a")]} onSetWorkspacePinned={onSetWorkspacePinned} />));
  await rightClick(rowFor("a"));
  await act(async () => menuItem(openMenu(), "chat.pinWorkspace").click());
  expect(onSetWorkspacePinned).toHaveBeenCalledWith("a", true);
});

it("分组内置顶与普通工作区分段排序且仅置顶行显示图钉", async () => {
  await act(async () => root.render(
    <AiChatSidebar
      repos={[]}
      sections={[{ id: "g", name: "分组", repos: [
        { ...repo("p1"), pinned: true },
        { ...repo("p2"), pinned: true },
        repo("r1"),
        repo("r2"),
      ] }]}
      onReorderWorkspaces={() => {}}
    />,
  ));
  const lists = [...node.querySelectorAll<HTMLElement>('[data-workspace-reorder-list="true"]')];
  expect(lists.map((list) => [...list.querySelectorAll<HTMLElement>("[data-workspace-id]")].map((row) => row.dataset.workspaceId))).toEqual([
    ["p1", "p2"], ["r1", "r2"],
  ]);
  expect(rowFor("p1").querySelector(".lucide-pin")).not.toBeNull();
  expect(rowFor("r1").querySelector(".lucide-pin")).toBeNull();
  // The glyph is aria-hidden; the pinned state reaches screen readers as
  // visually hidden text inside the row button.
  expect(rowFor("p1").querySelector(".sr-only")?.textContent).toBe("chat.workspacePinned");
  expect(rowFor("r1").querySelector(".sr-only")).toBeNull();
});

it("draft 新对话右键只提供删除,不暴露重命名/复制 ID/插件项", async () => {
  const onThreadAction = vi.fn();
  const onCopyThreadId = vi.fn();
  const dispose = sessionMenuRegistry.register({
    id: "plugin:auto-title:rename",
    label: () => "AI Rename",
    run: vi.fn(),
  });
  try {
    await act(async () => {
      root.render(
        <AiChatSidebar
          repos={[
            {
              id: "a",
              label: "a",
              defaultOpen: true,
              threads: [
                {
                  id: "new:codex:/ws/a",
                  label: "新对话",
                  time: "",
                  isDraft: true,
                },
              ],
            },
          ]}
          onThreadAction={onThreadAction}
          onCopyThreadId={onCopyThreadId}
        />,
      );
    });

    await rightClick(threadRow("新对话"));
    const menu = openMenu();
    // 草稿只能删除与分屏打开：重命名/复制 ID/插件项都不适用。
    expect([...menu.querySelectorAll("[role='menuitem']")].map((el) => el.textContent)).toEqual([
      "chat.splitRight",
      "chat.splitDown",
      "chat.deleteSession",
    ]);
    await act(async () => menuItem(menu, "chat.deleteSession").click());
    expect(onThreadAction).toHaveBeenCalledWith("new:codex:/ws/a", "delete");
    expect(onCopyThreadId).not.toHaveBeenCalled();
  } finally {
    dispose();
  }
});

it("keeps right-click inert when no thread handler is wired", async () => {
  await render([
    { id: "a", label: "a", defaultOpen: true, threads: [{ id: "t1", label: "孤独会话", time: "1分钟" }] },
  ]);
  await rightClick(threadRow("孤独会话"));
  expect(document.body.querySelector("[role='menu']")).toBeNull();
});

it("collapsed workspace groups keep their rows mounted for instant re-expand", async () => {
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[]}
        sections={[
          {
            id: "g1",
            name: "开源项目",
            repos: [repo("a"), repo("b")],
          },
        ]}
      />,
    );
  });
  const groupHeader = rowFor("开源项目");
  const repoRow = rowFor("a");

  await act(async () => groupHeader.click());

  expect(groupHeader.getAttribute("aria-expanded")).toBe("false");
  // Rows stay mounted under a clipped + inert region: remounting them would
  // recreate the row avatar <img> and flash the folder fallback on re-expand.
  const region = [...node.querySelectorAll<HTMLElement>("[aria-hidden='true']")].find(
    (el) => (el.getAttribute("class") ?? "").includes("transition-[height]"),
  );
  if (!region) throw new Error("no collapsed group region");
  expect(region.hasAttribute("inert")).toBe(true);
  expect(rowFor("a")).toBe(repoRow);

  await act(async () => groupHeader.click());

  expect(groupHeader.getAttribute("aria-expanded")).toBe("true");
  // Same DOM node, so the avatar image (once loaded) is never reloaded.
  expect(rowFor("a")).toBe(repoRow);
});

it("a group collapsed from a previous session mounts its rows on first expand", async () => {
  localStorage.setItem(
    "ccgui-next.sidebarCollapsedGroups:v1",
    JSON.stringify(["g1"]),
  );
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[]}
        sections={[{ id: "g1", name: "开源项目", repos: [repo("a")] }]}
      />,
    );
  });
  // keepMounted never force-mounts a group the user has not expanded in this
  // session: a persisted-collapsed group costs no row/avatar work at startup.
  expect(rowFor("开源项目").getAttribute("aria-expanded")).toBe("false");
  expect(
    [...node.querySelectorAll<HTMLElement>("button[aria-expanded]")].some((el) =>
      el.textContent?.includes("a"),
    ),
  ).toBe(false);

  await act(async () => rowFor("开源项目").click());
  expect(rowFor("a")).toBeTruthy();
});

it("renders empty groups instead of hiding them", async () => {
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[]}
        sections={[{ id: "g1", name: "开源项目", repos: [] }]}
      />,
    );
  });
  // A group with no members still renders its collapsible header — the
  // sidebar is where groups are created, so a fresh group must be visible.
  expect(rowFor("开源项目").getAttribute("aria-expanded")).toBe("true");
});

/** The scroll container carries the blank-area context-menu handler. */
function workspaceScrollArea(): HTMLElement {
  const el = node.querySelector<HTMLElement>(".overflow-y-auto");
  if (!el) throw new Error("no scroll container");
  return el;
}

function composerInput(): HTMLInputElement {
  const input = node.querySelector<HTMLInputElement>(
    "input[placeholder='settings.newGroupPlaceholder']",
  );
  if (!input) throw new Error("no group composer open");
  return input;
}

async function typeInto(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(
    window.HTMLInputElement.prototype,
    "value",
  )!.set!;
  await act(async () => {
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

it("creates a group from the blank-area right-click menu", async () => {
  const onCreateGroup = vi.fn((name: string) =>
    name.trim() ? null : "settings.groupNameRequired",
  );
  await act(async () => {
    root.render(<AiChatSidebar repos={[repo("a")]} onCreateGroup={onCreateGroup} />);
  });

  await rightClick(workspaceScrollArea());
  await act(async () => menuItem(openMenu(), "chat.newGroup").click());

  // A validation error keeps the composer open with the hint inline.
  await act(async () => {
    composerInput().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  });
  expect(onCreateGroup).toHaveBeenCalledWith("");
  expect(composerInput()).toBeTruthy();

  await typeInto(composerInput(), "中转站项目");
  await act(async () => {
    composerInput().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  });
  expect(onCreateGroup).toHaveBeenLastCalledWith("中转站项目");
  // Accepted (null) → the composer closes.
  expect(node.querySelector("input[placeholder='settings.newGroupPlaceholder']")).toBeNull();
});

it("keeps the blank-area menu off rows that own a context menu", async () => {
  const onWorkspaceAlias = vi.fn();
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[repo("a")]}
        onWorkspaceAlias={onWorkspaceAlias}
        onCreateGroup={() => null}
      />,
    );
  });

  // The workspace row's menu preventDefaults the event, so the container's
  // blank-area handler must stay out of it.
  await rightClick(rowFor("a"));
  const menu = openMenu();
  expect(menuItem(menu, "chat.setWorkspaceAlias")).toBeTruthy();
  expect(
    [...menu.querySelectorAll("[role='menuitem']")].some((el) =>
      el.textContent?.includes("chat.newGroup"),
    ),
  ).toBe(false);
});

function checkout(path: string, branch: string | null, overrides: Partial<WorktreeInfo> = {}): WorktreeInfo {
  return { path, branch, head: "abcdef0123456789", isMain: false, locked: false, prunable: false, ...overrides };
}

it("分离 HEAD 的 Worktree 保留登记的分支名、完整提示和会话开关", async () => {
  const branch = "pr-1607-fix-sidebar";
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/repo", "main", { isMain: true }), checkout("/repo-wt", null),
  ]);
  await render([{ ...repo("app", true), path: "/repo", worktrees: [{
    ...repo("child"), label: branch, path: "/repo-wt", worktree: { branch, prNumber: 1607 },
    threads: [{ label: "child chat", time: "" }],
  }] }]);
  const name = rowFor(branch);
  // A parent can contain worktrees without having its own conversation rows.
  expect(node.querySelector('svg[height^="-"]')).toBeNull();
  expect(name.textContent).toBe(branch);
  expect(name.getAttribute("aria-label")).toBe(branch);
  expect(name.title).toContain(branch);
  expect(name.title).toContain("/repo-wt");
  expect(name.title).toContain("abcdef0123456789");
  const arrow = name.querySelector(".lucide-chevron-right");
  if (!arrow) throw new Error("missing worktree disclosure arrow");
  expect(arrow.getAttribute("aria-hidden")).toBe("true");
  expect(arrow.classList.contains("rotate-90")).toBe(false);
  expect(name.querySelectorAll("svg")).toHaveLength(1);
  expect(rowFor("worktree.groupLabel").querySelector(".lucide-chevron-right")).not.toBeNull();
  expect(name.nextElementSibling?.querySelector(".lucide-git-commit-horizontal")).toBeTruthy();
  expect(name.getAttribute("aria-expanded")).toBe("false");
  await act(async () => { arrow.dispatchEvent(new MouseEvent("click", { bubbles: true })); });
  expect(name.getAttribute("aria-expanded")).toBe("true");
  expect(arrow.classList.contains("rotate-90")).toBe(true);
  expect(node.textContent).toContain("child chat");
  await act(async () => name.click());
  expect(name.getAttribute("aria-expanded")).toBe("false");
  expect(arrow.classList.contains("rotate-90")).toBe(false);
});

it.each([
  ["pr-1675-497", 1675, "feat(chat): 侧栏新增会话筛选"],
  ["pr-1675-482", 1675, undefined],
  ["pr-1675", 1675, undefined],
  ["pr-1675-file-preview-482", 1675, "File preview"],
  ["pr-16750-file-preview", 1675, undefined],
  ["pr-1675-file-preview", undefined, undefined],
] as const)("Worktree %s 显示完整分支名，PR 标题只进提示", async (branch, prNumber, prTitle) => {
  await render([{ ...repo("app", true), worktrees: [{
    ...repo("child"), label: branch, worktree: { branch, prNumber, prTitle },
    threads: [{ label: "对话标题", time: "" }],
  }] }]);
  const toggle = node.querySelector<HTMLButtonElement>(`button[aria-label="${branch}"]`)!;
  expect(toggle.textContent).toBe(branch);
  expect(toggle.title).toContain(branch);
  if (prTitle) expect(toggle.title).toContain(prTitle);
});

it("Worktree 保留用户别名，切换分支后显示当前分支并隐藏原分支的 PR 标题", async () => {
  const branch = "pr-1675-old";
  const worktree = { branch, prNumber: 1675, prTitle: "原分支标题" };
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/repo", "main", { isMain: true }), checkout("/alias", "other"),
    checkout("/switched", "pr-1675-new"),
  ]);
  await render([{ ...repo("app", true), path: "/repo", worktrees: [
    { ...repo("alias"), label: "pr-1675-my-alias", originalLabel: "alias", worktree, path: "/alias" },
    { ...repo("switched"), label: branch, originalLabel: "switched", worktree, path: "/switched" },
  ] }]);
  expect(rowFor("pr-1675-my-alias").title).toContain("other");
  const switched = rowFor("pr-1675-new");
  expect(switched.textContent).toBe("pr-1675-new");
  expect(switched.title).toContain("pr-1675-new");
  expect(switched.title).not.toContain(worktree.prTitle);
});

it("Worktrees 不重复展示主工作区，保留主会话，未登记的外部目录点击添加才登记", async () => {
  const parent = { ...repo("app", true), path: "/app", threads: [{ label: "main chat", time: "" }] };
  const workspaces: Workspace[] = [
    { id: "app", path: parent.path, name: "app", sortOrder: null, groupId: null, lastOpenedAt: null },
  ];
  useChatStore.setState({ workspaces });
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/app", "release/1.0.4", { isMain: true }),
    checkout("/app-mobile", "codex/mobile-app"),
    checkout("/gone", "gone", { prunable: true }),
  ]);
  const attached: Workspace = {
    ...workspaces[0], id: "mobile", path: "/app-mobile", name: "app-mobile", parentId: "app", kind: "worktree",
  };
  const add = vi.spyOn(ipc, "addWorktreeWorkspace").mockResolvedValue(attached);
  vi.spyOn(ipc, "listWorkspaces").mockResolvedValue([...workspaces, attached]);
  await render([parent]);
  expect(rowFor("worktree.groupLabel").textContent).toBe("worktree.groupLabel 1");
  expect(node.textContent).toContain("main chat");
  expect(node.textContent).not.toContain("release/1.0.4");
  expect(node.textContent).not.toContain("worktree.mainCheckout");
  expect(node.textContent).not.toContain("gone");
  expect(add).not.toHaveBeenCalled();
  const button = node.querySelector<HTMLButtonElement>('button[title*="/app-mobile"]')!;
  expect(button.textContent).toContain("codex/mobile-app");
  expect(button.querySelector(".lucide-plus")).not.toBeNull();
  expect(button.querySelector(".lucide-chevron-right")).toBeNull();
  await act(async () => button.click());
  expect(add).toHaveBeenCalledExactlyOnceWith("/app-mobile", "app", { worktree: { branch: "codex/mobile-app" } });
  expect(useChatStore.getState().workspaces).toContainEqual(attached);
});

it("按路径去重，保留已有别名和会话，不重复展示已归档或已单独登记的目录", async () => {
  const parent = {
    ...repo("app", true), path: "C:\\app",
    worktrees: [{ ...repo("wt", true), label: "alias", originalLabel: "app-wt", path: "C:\\App-WT\\", worktree: { branch: "old" },
      threads: [{ label: "my chat", time: "" }] }],
  };
  useChatStore.setState({ workspaces: [
    { path: "C:\\app-archived", id: "archived" }, { path: "C:\\app-standalone", id: "standalone" },
  ] as Workspace[], archivedWorkspaces: ["archived"] });
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("C:/app", null, { isMain: true }),
    checkout("C:/app-wt", "changed", { locked: true, lockReason: "testing" }),
    checkout("C:/app-archived", "archived-branch"),
    checkout("C:/app-standalone", "standalone-branch"),
    checkout("C:/app-detached", null),
  ]);
  await render([parent]);
  expect(rowFor("worktree.groupLabel").textContent).toContain(" 2");
  expect(node.textContent).not.toContain("worktree.mainCheckout");
  expect(rowFor("alias").title).toContain("changed");
  expect(node.textContent).toContain("my chat");
  expect(node.textContent).not.toContain("archived-branch");
  expect(node.textContent).not.toContain("standalone-branch");
  expect(node.textContent).toContain("app-detached");
  expect(node.textContent).toContain("worktree.detached");
});

it("只有主目录时不生成空分组，重新展开时能发现新增的工作树", async () => {
  const main = checkout("/repo", "main", { isMain: true });
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValueOnce([main]).mockResolvedValue([
    main, checkout("/external", "external-branch"),
  ]);
  await render([{ ...repo("app", true), path: "/repo" }]);
  expect(node.textContent).not.toContain("worktree.groupLabel");
  await act(async () => rowFor("app").click());
  await act(async () => rowFor("app").click());
  expect(node.textContent).toContain("external-branch");
});

it("多仓库清单隔离，已折叠前发起的旧查询不覆盖新结果，卸载后清理", async () => {
  let finish!: (value: WorktreeInfo[]) => void;
  const slow = new Promise<WorktreeInfo[]>((resolve) => { finish = resolve; });
  const main = checkout("/app", "main", { isMain: true });
  vi.spyOn(ipc, "gitWorktreeList").mockReturnValueOnce(slow).mockImplementation(async (path) =>
    path === "/app"
      ? [main, checkout("/app-link", "new-branch")]
      : [checkout("/other", "main", { isMain: true }), checkout("/locked", "other-branch", { locked: true })]);
  await render([{ ...repo("app", true), path: "/app" }, { ...repo("other", true), path: "/other" }]);
  await act(async () => rowFor("app").click());
  await act(async () => rowFor("app").click());
  await act(async () => finish([main, checkout("/stale", "stale-branch")]));
  expect(node.textContent).toContain("new-branch");
  expect(node.textContent).not.toContain("stale-branch");
  expect(node.textContent).toContain("other-branch");
  expect(useWorktreeStore.getState().gitByParent.other?.entries[1].locked).toBe(true);
  await render([]);
  expect(useWorktreeStore.getState().gitByParent).toEqual({});
});

it("Git 清单读取失败时保留已有会话，不误报失联，恢复后识别分支和失联登记", async () => {
  const parent = {
    ...repo("app", true), path: "/app",
    worktrees: [
      { ...repo("old", true), path: "/wt", worktree: { branch: "old" }, threads: [{ label: "chat-a", time: "" }] },
      { ...repo("removed"), path: "/removed" },
    ],
  };
  vi.spyOn(ipc, "gitWorktreeList").mockRejectedValueOnce("offline").mockResolvedValue([
    checkout("/app", "main", { isMain: true }), checkout("/wt", "live-branch"),
  ]);
  await render([parent]);
  expect(node.textContent).toContain("chat-a");
  expect(node.textContent).not.toContain("worktree.unlisted");
  await act(async () => rowFor("worktree.groupLabel").click());
  await act(async () => rowFor("worktree.groupLabel").click());
  expect(rowFor("live-branch").getAttribute("aria-expanded")).toBe("true");
  expect(node.textContent).toContain("chat-a");
  expect(node.textContent).toContain("worktree.unlisted");
});

it("添加失败保留入口，分离 HEAD 不伪造分支，重复点击只登记一次", async () => {
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/repo", "main", { isMain: true }), checkout("/detached", null),
  ]);
  let reject!: (error: Error) => void;
  const add = vi.spyOn(ipc, "addWorktreeWorkspace").mockReturnValue(new Promise((_, fail) => { reject = fail; }));
  await render([{ ...repo("app", true), path: "/repo" }]);
  const button = node.querySelector<HTMLButtonElement>('button[title*="/detached"]')!;
  await act(async () => button.click());
  expect(button.disabled).toBe(true);
  await act(async () => button.click());
  expect(add).toHaveBeenCalledExactlyOnceWith("/detached", "app", undefined);
  await act(async () => reject(new Error("offline")));
  expect(useChatStore.getState().actionError).toBe("worktree.attachFailed");
  expect(button.disabled).toBe(false);
});

it("单独打开关联工作树时不会挂载自己的兄弟目录", async () => {
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/app", "main", { isMain: true }),
    checkout("/mobile", "mobile"), checkout("/another", "another-branch"),
  ]);
  await render([{ ...repo("app-mobile", true), path: "/mobile" }]);
  expect(node.textContent).not.toContain("worktree.groupLabel");
});

it("worktree 子行 hover ＋ 在该 worktree 下新建会话", async () => {
  const onNewSessionInWorkspace = vi.fn();
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[
          {
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [],
            worktrees: [
              {
                id: "a::pr-1865",
                label: "pr-1865-fix",
                threads: [],
                worktree: { branch: "pr-1865-fix", prNumber: 1865 },
              },
            ],
          },
        ]}
        onNewSessionInWorkspace={onNewSessionInWorkspace}
      />,
    );
  });

  const childRow = node.querySelector<HTMLElement>('button[aria-label="pr-1865-fix"]');
  if (!childRow) throw new Error("no worktree child row");
  const plus = childRow.parentElement?.querySelector<HTMLElement>(
    'button[aria-label="chat.newSession"]',
  );
  if (!plus) throw new Error("no new-session button on the worktree row");

  await act(async () => plus.click());
  expect(onNewSessionInWorkspace).toHaveBeenCalledWith("a::pr-1865");
});

it("WORKTREES 分组折叠走高度动画：内容随收起动画卸载后才离开 DOM", async () => {
  // The bug: the group unmounted its rows the moment the header was clicked,
  // so the list popped away with no height animation.
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[
          {
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [],
            worktrees: [
              {
                id: "a::pr-1865",
                label: "pr-1865-fix",
                threads: [{ id: "t-1", label: "线程一", time: "1m" }],
                worktree: { branch: "pr-1865-fix", prNumber: 1865 },
              },
            ],
          },
        ]}
      />,
    );
  });

  const region = worktreeDisclosure();
  expect(region.className).toContain("transition-[height]");

  vi.useFakeTimers();
  try {
    const row = () => rowFor("worktree.groupLabel");
    const disclosure = region;
    const realRect = disclosure.getBoundingClientRect.bind(disclosure);
    let rectHeight = 120;
    vi.spyOn(disclosure, "getBoundingClientRect").mockImplementation(() => {
      const rect = realRect();
      return { ...rect, height: rectHeight, top: 0, bottom: rectHeight } as DOMRect;
    });
    const regionHeight = () => disclosure.getBoundingClientRect().height;
    const pendingBeforeClose = vi.getTimerCount();
    await act(async () => row().click());

    // Collapsed now, but the rows stay mounted so the height can clip shut.
    expect(region.className).toContain("transition-[height]");
    expect(region.getAttribute("aria-hidden")).toBe("true");
    expect(region.hasAttribute("inert")).toBe(true);
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
    await act(async () => {
      vi.advanceTimersByTime(80);
    });
    rectHeight = 70; // halfway down the real transition before reversing.
    const midCollapseHeight = regionHeight();
    expect(midCollapseHeight).toBe(70);
    expect(vi.getTimerCount()).toBeGreaterThan(pendingBeforeClose);

    await act(async () => row().click());
    expect(region.getAttribute("aria-hidden")).toBe("false");
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
    const reversalDuration = Number.parseFloat(region.style.transitionDuration);
    expect(reversalDuration).toBeGreaterThan(0);
    expect(reversalDuration).toBeLessThan(280);
    await act(async () => {
      vi.advanceTimersByTime(100);
    });
    const nextHeight = regionHeight();
    expect(nextHeight).toBeGreaterThanOrEqual(midCollapseHeight);
    await act(async () => {
      vi.advanceTimersByTime(100);
    });
    rectHeight = 120;
    expect(regionHeight()).toBeGreaterThanOrEqual(nextHeight);
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
    await act(async () => {
      vi.advanceTimersByTime(400);
    });
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();

    // Reverse a second close all the way to 0, then verify delayed unmount occurs.
    await act(async () => row().click());
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeNull();

    await act(async () => rowFor("worktree.groupLabel").click());
    expect(region.className).toContain("transition-[height]");
    expect(region.getAttribute("aria-hidden")).toBe("false");
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
  } finally {
    vi.useRealTimers();
  }
});

it("WORKTREES 分组折叠立即尊重 reduced motion", async () => {
  const media = vi.spyOn(window, "matchMedia").mockImplementation((query) => ({
    matches: query === "(prefers-reduced-motion: reduce)",
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  }));
  try {
    await act(async () => {
      root.render(
        <AiChatSidebar
          repos={[{
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [],
            worktrees: [{
              id: "a::pr-1865",
              label: "pr-1865-fix",
              threads: [{ id: "t-1", label: "线程一", time: "1m" }],
              worktree: { branch: "pr-1865-fix", prNumber: 1865 },
            }],
          }]}
        />,
      );
    });
    vi.useFakeTimers();
    const groupRow = rowFor("worktree.groupLabel");
    const region = worktreeDisclosure();
    try {
      await act(async () => groupRow.click());
      expect(region.style.height).toBe("0px");
      vi.advanceTimersByTime(1000);
      expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeNull();
      await act(async () => groupRow.click());
      expect(region.style.transitionDuration).toBe("0ms");
    } finally {
      vi.useRealTimers();
    }
  } finally {
    media.mockRestore();
  }
});
it("收起的 worktree 子行聚合显示运行中状态点，展开后让位给各线程行", async () => {
  // 子行折叠时看不到线程行自己的呼吸点，不知道里面有没有会话在跑——
  // 聚合点把这层信息提到子行上；展开后各线程行已有自己的点，聚合点退出。
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[
          {
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [],
            worktrees: [
              {
                id: "a::wt-run",
                label: "wt-run",
                threads: [
                  { id: "t-run", label: "运行中会话", time: "", streaming: true },
                  { id: "t-done", label: "已完成会话", time: "" },
                ],
                worktree: { branch: "wt-run" },
              },
              {
                id: "a::wt-retry",
                label: "wt-retry",
                threads: [
                  { id: "t-retry", label: "退避会话", time: "", streaming: true, retrying: true },
                ],
                worktree: { branch: "wt-retry" },
              },
            ],
          },
        ]}
      />,
    );
  });

  const runRow = node.querySelector<HTMLElement>('button[aria-label="wt-run"]');
  const retryRow = node.querySelector<HTMLElement>('button[aria-label="wt-retry"]');
  if (!runRow || !retryRow) throw new Error("no worktree child rows");

  // Collapsed children carry the aggregate dot; all-retrying degrades to the
  // static variant, same as a thread row.
  const runDot = runRow.querySelector(".sidebar-thread-status");
  expect(runDot?.classList.contains("sidebar-thread-status-processing")).toBe(true);
  expect(runDot?.classList.contains("sidebar-thread-status-retrying")).toBe(false);
  const retryDot = retryRow.querySelector(".sidebar-thread-status");
  expect(retryDot?.classList.contains("sidebar-thread-status-retrying")).toBe(true);

  // Expanding hands the indicator back to the thread rows.
  await act(async () => runRow.click());
  expect(runRow.querySelector(".sidebar-thread-status")).toBeNull();
  const threadDot = threadRow("运行中会话").querySelector(".sidebar-thread-status");
  expect(threadDot?.classList.contains("sidebar-thread-status-processing")).toBe(true);
});

it("工作区头行透传名下所有会话的运行状态（worktree 子级也计入）", async () => {
  // 会话行自己的点只在展开/可见时看得到；工作区行的聚合点让收起与展开
  // 两种形态都能一眼看出这个项目还有东西在跑。
  await render([
    {
      id: "ws-run",
      label: "ws-run",
      defaultOpen: true,
      threads: [
        { id: "t-run", label: "运行中会话", time: "", streaming: true },
        { id: "t-done", label: "已完成会话", time: "" },
      ],
    },
    {
      id: "ws-wt",
      label: "ws-wt",
      threads: [],
      worktrees: [
        {
          id: "ws-wt::child",
          label: "child",
          threads: [
            { id: "t-child-retry", label: "退避会话", time: "", streaming: true, retrying: true },
          ],
          worktree: { branch: "child" },
        },
      ],
    },
    {
      id: "ws-idle",
      label: "ws-idle",
      threads: [{ id: "t-idle", label: "空闲会话", time: "" }],
    },
  ]);

  // 展开的工作区照样带聚合点，与会话行自己的点并存。
  const runDot = rowFor("ws-run").querySelector(".sidebar-thread-status");
  expect(runDot?.classList.contains("sidebar-thread-status-processing")).toBe(true);
  expect(runDot?.classList.contains("sidebar-thread-status-retrying")).toBe(false);

  // worktree 子工作区里的会话也算：全部退避重试时降为静态点。
  const wtDot = rowFor("ws-wt").querySelector(".sidebar-thread-status");
  expect(wtDot?.classList.contains("sidebar-thread-status-processing")).toBe(true);
  expect(wtDot?.classList.contains("sidebar-thread-status-retrying")).toBe(true);

  // 名下没有运行中会话的工作区不渲染点。
  expect(rowFor("ws-idle").querySelector(".sidebar-thread-status")).toBeNull();
});

/** The innermost disclosure region holding the worktree child rows. */
function worktreeDisclosure(): HTMLElement {
  const regions = [...node.querySelectorAll<HTMLElement>('div[class*="transition-[height]"]')]
    .filter((el) => el.querySelector('button[aria-label="pr-1865-fix"]'));
  const region = regions[regions.length - 1];
  if (!region) throw new Error("no worktree group disclosure");
  return region;
}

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
    (el) => el.textContent?.includes("Claude Code"),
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
    (el) => el.textContent?.includes("Kimi CLI"),
  );
  expect(kimiRow).toBeDefined();
  const onlyIn = (row: HTMLElement) =>
    [...row.parentElement!.querySelectorAll("button")].some(
      (el) => el.textContent === "chat.engineFilterOnly",
    );
  expect(onlyIn(kimiRow!)).toBe(false);
  const claudeRow = [...document.querySelectorAll<HTMLElement>("button[aria-pressed]")].find(
    (el) => el.textContent?.includes("Claude Code"),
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

it("hides the engine filter when only one engine has sessions", async () => {
  await render([
    { id: "a", label: "a", threads: [{ id: "claude/c1", label: "c1", engine: "claude", time: "" }] },
  ]);
  expect(node.querySelector('[aria-label="chat.engineFilter"]')).toBeNull();
});

it("does not reopen the filter popover by itself once the button comes back", async () => {
  // Grouped layout keeps the button visible with a single engine; switching
  // back to the time layout hides it while the popover is open.
  localStorage.setItem(FILTER_KEY, JSON.stringify({ hidden: [], grouped: true }));
  const single: AiChatRepo[] = [
    { id: "a", label: "a", threads: [{ id: "claude/c1", label: "c1", engine: "claude", time: "" }] },
  ];
  await render(single);
  await act(async () =>
    node.querySelector<HTMLElement>('[aria-label="chat.engineFilter"]')!.click(),
  );
  const mixed = [...document.querySelectorAll<HTMLElement>("button")].find(
    (el) => el.textContent === "chat.sessionLayoutMixed",
  );
  await act(async () => mixed!.click());
  expect(node.querySelector('[aria-label="chat.engineFilter"]')).toBeNull();

  // A second engine brings the button back: the popover must stay closed.
  await render(mixedRepos());
  expect(node.querySelector('[aria-label="chat.engineFilter"]')).not.toBeNull();
  expect(document.querySelector('[role="dialog"]')).toBeNull();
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

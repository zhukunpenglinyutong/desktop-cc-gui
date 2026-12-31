import { platform, repo, node, root, rowFor, render, threadRow, openMenu, menuItem, rightClick } from "./ai-chat-sidebar-fixture";
import { act } from "react";
import { expect, it, vi } from "vitest";
import { sessionMenuRegistry, workspaceMenuRegistry } from "@ccgui/plugin-sdk";
import type { SessionMeta } from "@/lib/ipc";
import { useWorktreeStore } from "@/features/worktree/store";
import { useChatStore } from "@/features/chat/store";
import { AiChatSidebar } from "./ai-chat-sidebar";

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

async function startGroup(onCreateGroup: (name: string) => string | null) {
  await act(async () => {
    root.render(<AiChatSidebar repos={[repo("a")]} onCreateGroup={onCreateGroup} />);
  });
  const add = [...workspaceScrollArea().querySelectorAll("button")].find(button => button.textContent === "chat.newGroup");
  await act(async () => add!.click());
  await act(async () => composerInput().focus());
  return composerInput();
}

it("侧栏新建分组在输入法选字时不提交，点击空白处失焦后只创建一次", async () => {
  const onCreateGroup = vi.fn(() => null);
  const input = await startGroup(onCreateGroup);
  await typeInto(input, "测试环境");
  await act(async () => {
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true }));
  });
  expect(onCreateGroup).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(input);
  await act(async () => input.blur());
  expect(onCreateGroup).toHaveBeenCalledExactlyOnceWith("测试环境");
  expect(input.isConnected).toBe(false);
});

it("失焦时遇到重名保留分组名称和提示，修改后可再次提交", async () => {
  const onCreateGroup = vi.fn((name: string) => name === "已有" ? "settings.groupNameDuplicate" : null);
  const input = await startGroup(onCreateGroup);
  await typeInto(input, "已有");
  await act(async () => input.blur());
  expect(composerInput().value).toBe("已有");
  expect(node.textContent).toContain("settings.groupNameDuplicate");
  await act(async () => input.focus());
  await typeInto(input, "新名称");
  expect(node.textContent).not.toContain("settings.groupNameDuplicate");
  await act(async () => input.blur());
  expect(onCreateGroup.mock.calls).toEqual([["已有"], ["新名称"]]);
  expect(input.isConnected).toBe(false);
});

it.each(["", "   ", "取消创建"])("空白名称失焦或按 Esc 时取消新建分组（%s）", async name => {
  const onCreateGroup = vi.fn(() => null);
  const input = await startGroup(onCreateGroup);
  await typeInto(input, name);
  await act(async () => {
    if (name.trim()) input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    input.blur();
  });
  expect(onCreateGroup).not.toHaveBeenCalled();
  expect(input.isConnected).toBe(false);
});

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
    const input = composerInput();
    input.focus();
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    input.blur();
  });
  expect(onCreateGroup).toHaveBeenCalledTimes(2);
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

it("分组行只有折叠按钮，右键管理该组，不冒泡出空白菜单", async () => {
  const onGroupAction = vi.fn();
  await act(async () => root.render(
    <AiChatSidebar
      repos={[repo("a")]}
      sections={[{ id: null, name: "", repos: [repo("a")] }, { id: "g", name: "线上服务器", repos: [] }]}
      onCreateGroup={() => null}
      onGroupAction={onGroupAction}
    />,
  ));
  const header = rowFor("线上服务器");
  expect(header.textContent).toBe("线上服务器");
  expect(header.querySelectorAll("svg")).toHaveLength(1);
  expect(header.lastElementChild?.classList.contains("lucide-chevron-right")).toBe(true);
  expect(header.querySelector(".lucide-ellipsis")).toBeNull();
  expect(header.parentElement?.querySelectorAll(":scope > button")).toHaveLength(1);
  await act(async () => header.click());
  expect(header.getAttribute("aria-expanded")).toBe("false");
  await rightClick(header);
  expect(openMenu().textContent).not.toContain("chat.newGroup");
  expect(openMenu().textContent).not.toContain("chat.addWorkspace"); // Web
  await act(async () => menuItem(openMenu(), "chat.deleteGroup").click());
  expect(onGroupAction).toHaveBeenCalledWith("g", "delete");
  expect(header.getAttribute("aria-expanded")).toBe("false");
});

it("桌面端空分组只提供一行添加入口，点击时指定该组", async () => {
  platform.isWeb = false;
  const onGroupAction = vi.fn();
  await act(async () => root.render(
    <AiChatSidebar
      sections={[{ id: "empty", name: "313", repos: [] }]}
      onGroupAction={onGroupAction}
    />,
  ));
  const section = node.querySelector('[data-workspace-drop-target="empty"]')!;
  expect(section.textContent).not.toContain("chat.emptyGroup");
  const buttons = [...section.querySelectorAll("button")];
  expect(buttons.map(button => button.textContent)).toEqual(["313", "chat.addWorkspace"]);
  await act(async () => buttons[1].click());
  expect(onGroupAction).toHaveBeenCalledExactlyOnceWith("empty", "add");
  expect(buttons[0].getAttribute("aria-expanded")).toBe("true");
});

it("桌面端分组右键可添加工作区，空工作区的新会话直接指定该目录", async () => {
  platform.isWeb = false;
  const onGroupAction = vi.fn();
  const onNewSessionInWorkspace = vi.fn();
  const repos = [repo("运维脚本", true)];
  await act(async () => root.render(
    <AiChatSidebar
      repos={repos}
      sections={[{ id: "g", name: "线上服务器", repos }]}
      onNewSessionInWorkspace={onNewSessionInWorkspace}
      onGroupAction={onGroupAction}
    />,
  ));
  const header = rowFor("线上服务器");
  expect(header.textContent).toBe("线上服务器");
  await rightClick(header);
  await act(async () => menuItem(openMenu(), "chat.addWorkspace").click());
  expect(onGroupAction).toHaveBeenCalledExactlyOnceWith("g", "add");
  const create = [...node.querySelectorAll("button")].find(b => b.textContent === "chat.newSession" && !b.closest("nav"));
  await act(async () => create!.click());
  expect(onNewSessionInWorkspace).toHaveBeenCalledExactlyOnceWith("运维脚本");
});

it("选中折叠分组内的 worktree 时展开每一层，用户再次收起后不反复展开", async () => {
  localStorage.setItem("ccgui-next.sidebarCollapsedGroups:v1", '["g"]');
  useWorktreeStore.setState({ collapsedGroups: { parent: true } });
  const child = { ...repo("branch"), worktree: { branch: "branch" } };
  const repos = [{ ...repo("parent"), worktrees: [child] }];
  const target = { id: child.id! };
  const show = () => act(async () => root.render(
    <AiChatSidebar repos={repos} revealWorkspace={target}
      sections={[{ id: "g", name: "线上服务器", repos }]} />,
  ));
  await show();
  expect(rowFor("线上服务器").getAttribute("aria-expanded")).toBe("true");
  expect(rowFor("parent").getAttribute("aria-expanded")).toBe("true");
  expect(rowFor("branch").getAttribute("aria-expanded")).toBe("true");
  expect(useWorktreeStore.getState().collapsedGroups.parent).toBeUndefined();
  await act(async () => rowFor("线上服务器").click());
  await show();
  expect(rowFor("线上服务器").getAttribute("aria-expanded")).toBe("false");
});

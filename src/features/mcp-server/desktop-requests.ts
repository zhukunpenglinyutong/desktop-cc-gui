import { mcpToolRegistry } from "@ccgui/plugin-sdk";
import { useChatStore } from "@/features/chat/store";
import { ipc, worktreeMetaOf, type Workspace } from "@/lib/ipc";
import { listen } from "@/lib/transport";
import { subscribeTauriEvent } from "@/hooks/use-tauri-event";
import { startPluginChatRun } from "@/features/plugins/runtime/session-run-bridge";
import { createPluginWorktree } from "@/features/plugins/runtime/worktree-bridge";
import {
  defaultWorktreePath,
  parsePrInput,
  randomBranchSuffix,
  suggestPrBranch,
} from "@/features/worktree/pr-input";
import { createBranchWorktree } from "./create-worktree";

/**
 * 设置 → MCP 服务 的桌面端执行者：后端 MCP 服务把建 worktree、开会话的请求
 * 只发给主窗口（`mcp-server://request`），这里经宿主的 worktree store 和
 * session-run-bridge 执行，再用 `mcp_server_reply` 回话。
 * 所以 MCP 建的 worktree 有创建进度行，开的会话进侧栏、可看可停，和用户
 * 自己点出来的一样。
 */

/** 宿主 bridge 记录这些轮次与 worktree 时用的属主 id；带冒号，任何插件 id
 *  都不可能和它相同，插件就停不掉 MCP 开的会话。 */
const OWNER = "host:mcp-server";
/** 报错里最多列出几个已打开的工作区，帮调用方改对路径。 */
const LISTED_WORKSPACES = 20;

interface McpRequest {
  requestId: string;
  kind: string;
  args: Record<string, unknown>;
}

/** 同一仓库同一 PR 正在建的 worktree：重试或并发调用等同一次创建，不另建一个。 */
const creating = new Map<string, Promise<unknown>>();

/** 只在桌面端调用；返回的函数取消订阅（effect 清理、HMR 时不重复挂）。 */
export function startMcpServerRequests(): () => void {
  const stopListening = subscribeTauriEvent(() =>
    listen<McpRequest>("mcp-server://request", (event) => {
      void answer(event.payload);
    }),
  );
  const stopSyncing = syncPluginTools();
  return () => {
    stopListening();
    stopSyncing();
  };
}

/** 插件开放的工具（`ctx.mcp.registerTool`）一变就同步给后端，`tools/list`
 *  不用等窗口回话。 */
function syncPluginTools(): () => void {
  const push = () => {
    const tools = mcpToolRegistry
      .getSnapshot()
      .map(({ name, description, inputSchema }) => ({ name, description, inputSchema }));
    ipc.mcpServerSetPluginTools(tools).catch((cause: unknown) => {
      console.error("[mcp-server] plugin tools not synced", cause);
    });
  };
  push();
  const unsubscribe = mcpToolRegistry.subscribe(push);
  return () => {
    unsubscribe();
  };
}

async function answer(request: McpRequest): Promise<void> {
  let result: unknown = null;
  let error: string | null = null;
  try {
    result = await handle(request);
  } catch (cause) {
    error = cause instanceof Error ? cause.message : String(cause);
  }
  await ipc.mcpServerReply(request.requestId, result, error).catch(() => {
    // 回不去时后端会按超时给调用方报错，这里没有别的可做。
  });
}

export async function handle(request: McpRequest): Promise<unknown> {
  const args = request.args;
  switch (request.kind) {
    case "open_pr_worktree":
      return openPrWorktree(text(args.repoPath), text(args.pr));
    case "create_worktree":
      return createBranchWorktree(
        text(args.repoPath),
        text(args.branch),
        args.existingBranch === true,
        optionalText(args.baseRef),
      );
    case "run":
      return startRun(args);
    case "plugin_tool":
      return runPluginTool(text(args.name), args.args);
    default:
      throw new Error(`unknown request ${request.kind}`);
  }
}

async function openPrWorktree(repoPath: string, pr: string) {
  const workspaces = useChatStore.getState().workspaces;
  const repos = workspaces.filter((workspace) => workspace.kind !== "worktree");
  const repo = repos.find((workspace) => workspace.path === repoPath);
  if (!repo) throw new Error(notOpen("repo_path", repoPath, repos));
  const prNumber = parsePrInput(pr);
  if (!prNumber) throw new Error("pr must be a PR number, #number or GitHub URL");

  const key = `${repo.id}#${prNumber}`;
  const inFlight = creating.get(key);
  if (inFlight) return inFlight;
  const existing = workspaces.find(
    (workspace) =>
      workspace.kind === "worktree" &&
      workspace.parentId === repo.id &&
      worktreeMetaOf(workspace)?.prNumber === prNumber,
  );
  if (existing) {
    return {
      worktreePath: existing.path,
      branch: worktreeMetaOf(existing)?.branch ?? null,
      created: false,
    };
  }

  const creation = createPrWorktree(repo, repoPath, pr, prNumber);
  creating.set(key, creation);
  try {
    return await creation;
  } finally {
    creating.delete(key);
  }
}

async function createPrWorktree(repo: Workspace, repoPath: string, pr: string, prNumber: number) {
  const suffix = randomBranchSuffix();
  const draft = suggestPrBranch(prNumber, null, suffix);
  const preview = await ipc.gitResolvePr(repoPath, pr, draft, defaultWorktreePath(repoPath, draft));
  const branch = suggestPrBranch(prNumber, preview.title, suffix);
  const prUrl = pr.includes("github.com")
    ? pr
    : preview.repo
      ? `https://github.com/${preview.repo}/pull/${prNumber}`
      : null;
  const { worktreePath } = await createPluginWorktree(OWNER, {
    repoPath,
    parentWorkspaceId: repo.id,
    branch,
    prNumber,
    prTitle: preview.title ?? null,
    prUrl,
  });
  return {
    worktreePath,
    branch,
    created: true,
    pr: {
      number: prNumber,
      url: prUrl,
      title: preview.title ?? null,
      author: preview.author ?? null,
      additions: preview.additions ?? null,
      deletions: preview.deletions ?? null,
      state: preview.state ?? null,
    },
  };
}

async function startRun(args: Record<string, unknown>) {
  const workspacePath = text(args.workspacePath);
  const workspaces = useChatStore.getState().workspaces;
  if (!workspaces.some((workspace) => workspace.path === workspacePath)) {
    throw new Error(notOpen("workspace_path", workspacePath, workspaces));
  }
  return startPluginChatRun(OWNER, {
    engine: text(args.engine),
    prompt: text(args.prompt),
    workspacePath,
    model: optionalText(args.model),
    effort: optionalText(args.effort),
    sessionId: optionalText(args.sessionId),
  });
}

async function runPluginTool(name: string, args: unknown) {
  const tool = mcpToolRegistry.getSnapshot().find((entry) => entry.name === name);
  if (!tool) throw new Error(`${name} is not offered by any enabled plugin`);
  const result = await tool.run(isRecord(args) ? args : {});
  // Serialized here: a value IPC can't carry fails the call instead of timing it out.
  return JSON.parse(JSON.stringify(result ?? null) ?? "null");
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function notOpen(field: string, path: string, open: Workspace[]): string {
  const listed = open.slice(0, LISTED_WORKSPACES).map((workspace) => workspace.path);
  return `${field} ${path} is not open in CC GUI. Open ones: ${listed.join(", ") || "none"}`;
}

function text(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function optionalText(value: unknown): string | null {
  return typeof value === "string" && value.trim() ? value : null;
}

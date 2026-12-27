import { invoke } from "../transport";
import { withGrantRetry } from "../grant";
import type {
  BotConfig, MemoryEntry, PendingMemoryWrite, MemoryWriteOutcome, MemoryReviewOutcome,
  MemoryView, BotPatch, BotCreateInput, BuiltInAgentCatalogView, BuiltInAgentPrompt,
  ResolvedBuiltInAgent, PromptScope, CustomPromptEntry, PromptDirs,
} from "./agents";

export const agentsCommands = {
  // bots — one directory per bot under ~/.ccgui-next/bots (app home, so no
  // grant flow); picked via the composer `#` menu, managed in settings.
  // bot_update takes a patch; absent fields stay unchanged.
  listBots: () => invoke<BotConfig[]>("bot_list"),
  createBot: (input: BotCreateInput) => invoke<BotConfig>("bot_create", { input }),
  updateBot: (id: string, patch: BotPatch) =>
    invoke<BotConfig | null>("bot_update", { id, patch }),
  deleteBot: (id: string) => invoke<boolean>("bot_delete", { id }),
  duplicateBot: (id: string) => invoke<BotConfig | null>("bot_duplicate", { id }),
  // 记忆（memory/mcp.rs）：两个账本、写入前扫描 + 容量闸。写入失败时 reject
  // 的值是 MemoryErrorPayload（对象，或 JSON 字符串）——用 memoryErrorMessage
  // 转成用户可读文案。
  memoryList: (botId: string | null) => invoke<MemoryView>("memory_list", { botId }),
  memoryAdd: (args: { botId: string | null; target: "memory" | "user"; content: string }) =>
    invoke<MemoryEntry>("memory_add", args),
  memoryUpdate: (id: string, content: string) =>
    invoke<MemoryEntry>("memory_update", { id, content }),
  memoryRemove: (id: string) => invoke<void>("memory_remove", { id }),
  memoryClear: (args: { botId: string | null; target: "memory" | "user" }) =>
    invoke<number>("memory_clear", args),
  memoryPendingApprove: (id: string) =>
    invoke<MemoryWriteOutcome>("memory_pending_approve", { id }),
  memoryPendingReject: (id: string) =>
    invoke<PendingMemoryWrite>("memory_pending_reject", { id }),
  /** 后台复盘：用该引擎已配置的 API 渠道整理一段对话。失败原因收在返回值里
   *  （status=skipped/failed），不抛异常。 */
  memoryReview: (args: {
    botId: string;
    engine: string;
    providerId?: string | null;
    model?: string | null;
    transcript: string;
  }) => invoke<MemoryReviewOutcome>("memory_review", args),
  // built-in agent catalog — bundled read-only personas (resources/
  // agent-catalogs); enabled ids live in app settings. The composer `#`
  // menu merges enabled ones; sendPrompt resolves the current prompt via
  // resolveEnabledBuiltInAgent at send time.
  listBuiltInAgents: (locale: string) =>
    invoke<BuiltInAgentCatalogView>("list_built_in_agents", { locale }),
  setBuiltInAgentEnabled: (agentId: string, enabled: boolean) =>
    invoke<null>("set_built_in_agent_enabled", { agentId, enabled }),
  setBuiltInAgentDivisionEnabled: (divisionId: string, enabled: boolean) =>
    invoke<null>("set_built_in_agent_division_enabled", { divisionId, enabled }),
  getBuiltInAgentPrompt: (agentId: string) =>
    invoke<BuiltInAgentPrompt>("get_built_in_agent_prompt", { agentId }),
  resolveEnabledBuiltInAgent: (agentId: string) =>
    invoke<ResolvedBuiltInAgent>("resolve_enabled_built_in_agent", { agentId }),
  // custom prompts — markdown + frontmatter files under
  // <root>/.ccgui/prompts (workspace scope) or ~/.ccgui-next/prompts
  // (global scope); picked via the composer `!` menu, managed in settings.
  listPrompts: (path: string) =>
    withGrantRetry(() => invoke<CustomPromptEntry[]>("prompts_list", { path })),
  createPrompt: (
    path: string,
    scope: PromptScope,
    input: { name: string; description?: string; argumentHint?: string; content: string },
  ) =>
    withGrantRetry(() =>
      invoke<CustomPromptEntry>("prompts_create", { path, scope, ...input }),
    ),
  /** Partial update keyed by the entry's current file path. */
  updatePrompt: (
    path: string,
    promptPath: string,
    updates: { name?: string; description?: string; argumentHint?: string; content?: string },
  ) =>
    withGrantRetry(() =>
      invoke<CustomPromptEntry>("prompts_update", { path, promptPath, updates }),
    ),
  deletePrompt: (path: string, promptPath: string) =>
    withGrantRetry(() => invoke<boolean>("prompts_delete", { path, promptPath })),
  /** Move a prompt file between the workspace and global directories. */
  movePrompt: (path: string, promptPath: string, scope: PromptScope) =>
    withGrantRetry(() =>
      invoke<CustomPromptEntry>("prompts_move", { path, promptPath, scope }),
    ),
  /** Absolute prompts directories for a workspace root (settings display). */
  promptsDirs: (path: string) => invoke<PromptDirs>("prompts_dirs", { path }),
};

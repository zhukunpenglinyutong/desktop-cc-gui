import { invoke } from "../transport";
import { withGrantRetry } from "../grant";
import type {
  Workspace, DirEntry, FileContent, FileOpResult, PasteClipboardResult, SearchHit,
  FileIndexEntry, SlashCommandEntry, SymbolQuery, SymbolSources, TerminalHostInfo,
} from "./workspace";

export const workspaceCommands = {
  listWorkspaces: () => invoke<Workspace[]>("list_workspaces"),
  addWorkspace: (path: string, meta?: Record<string, unknown>) =>
    invoke<Workspace>("add_workspace", { path, meta: meta ?? null }),
  /** Attach a discovered local checkout. The host verifies the parent, link
   *  and expected meta.worktree.branch (absent for detached HEAD), then inserts
   *  without overwriting an existing workspace. */
  addWorktreeWorkspace: (path: string, parentId: string, meta?: Record<string, unknown>) =>
    invoke<Workspace>("add_workspace", {
      path,
      meta: meta ?? null,
      kind: "worktree",
      parentId,
    }),
  /** Plugin-scoped workspace registration: the Rust side re-checks the
   *  plugin's manifest grants (host:workspace; meta.wsl additionally needs
   *  host:workspace:remote) — the server-side counterpart of the JS gate in
   *  plugins/runtime/context.ts. pluginId is injected by the host bridge. */
  pluginAddWorkspace: (pluginId: string, path: string, meta?: Record<string, unknown>) =>
    invoke<Workspace>("plugin_add_workspace", { pluginId, path, meta: meta ?? null }),
  reorderWorkspaces: (ids: string[]) => invoke<void>("reorder_workspaces", { ids }),
  setWorkspacePinned: (id: string, pinned: boolean) => invoke<void>("set_workspace_pinned", { id, pinned }),
  removeWorkspace: (id: string) => invoke<void>("remove_workspace", { id }),
  setWorkspaceGroup: (id: string, groupId: string | null) =>
    invoke<void>("set_workspace_group", { id, groupId }),
  // terminal
  terminalHostInfo: () => invoke<TerminalHostInfo>("terminal_host_info"),
  /** Idempotent: re-opening a live session id is a no-op on the backend. */
  terminalOpen: (args: { id: string; cwd: string; cols: number; rows: number }) =>
    invoke<void>("terminal_open", args),
  terminalWrite: (id: string, data: string) =>
    invoke<void>("terminal_write", { id, data }),
  terminalResize: (id: string, cols: number, rows: number) =>
    invoke<void>("terminal_resize", { id, cols, rows }),
  /** No-op when the session is already gone. */
  terminalClose: (id: string) => invoke<void>("terminal_close", { id }),
  // files — every command goes through withGrantRetry so an outside-roots
  // rejection becomes a one-click grant prompt + retry (see lib/grant.ts).
  /** `gitIgnoreRoot` (the file tree's root) opts into per-entry `ignored`
   *  flags; callers that only need names leave it out and skip the Git work. */
  listDir: (path: string, opts?: { gitIgnoreRoot?: string }) =>
    withGrantRetry(() =>
      invoke<DirEntry[]>("list_dir", { path, gitIgnoreRoot: opts?.gitIgnoreRoot }),
    ),
  readFile: (path: string, encoding?: "utf-8" | "gbk") =>
    withGrantRetry(() => invoke<FileContent>("read_file", { path, encoding: encoding ?? null })),
  writeFile: (
    path: string,
    content: string,
    encoding?: "utf-8" | "gbk",
    bom?: boolean,
    lineEnding?: "lf" | "crlf" | "cr",
  ) =>
    withGrantRetry(() => invoke<void>("write_file", {
      path,
      content,
      encoding: encoding ?? null,
      bom: bom ?? false,
      lineEnding: lineEnding ?? null,
    })),
  /** Desktop-only Markdown export: native save dialog + direct backend write
   *  to the user-selected destination without widening writeFile's boundary. */
  saveMarkdownExport: (
    title: string,
    defaultFilename: string,
    content: string,
  ) =>
    invoke<string | null>("save_markdown_export", {
      title,
      defaultFilename,
      content,
    }),
  createDir: (path: string) => withGrantRetry(() => invoke<void>("create_dir", { path })),
  /** Fails when the file already exists (unlike write_file, which overwrites). */
  createFile: (path: string) => withGrantRetry(() => invoke<void>("create_file", { path })),
  renameItem: (from: string, to: string) =>
    withGrantRetry(() => invoke<void>("rename_item", { from, to })),
  trashItem: (path: string) => withGrantRetry(() => invoke<void>("trash_item", { path })),
  duplicateItem: (path: string) =>
    withGrantRetry(() => invoke<FileOpResult>("duplicate_item", { path })),
  pasteItem: (source: string, targetDir: string) =>
    withGrantRetry(() => invoke<FileOpResult>("paste_item", { source, targetDir })),
  /** Copy whatever file list the OS clipboard holds into `targetDir`. The
   *  host reads the clipboard itself — source paths never come over IPC —
   *  and the web bridge answers with an empty list. */
  pasteClipboardItems: (targetDir: string) =>
    withGrantRetry(() =>
      invoke<PasteClipboardResult>("paste_clipboard_items", { targetDir }),
    ),
  searchText: (path: string, query: string) =>
    withGrantRetry(() => invoke<SearchHit[]>("search_text", { path, query })),
  // Navigation is confined to an already open workspace. A click in source
  // must never prompt to grant a directory from an import statement.
  findSymbolSources: (path: string, query: SymbolQuery) =>
    invoke<SymbolSources>("find_symbol_sources", { path, query }),
  /** Whole-tree file index for the composer @-mention picker (relative
   * paths; backend caps at 20k entries). */
  listFileIndex: (path: string, includeIgnored = false) =>
    withGrantRetry(() =>
      invoke<FileIndexEntry[]>("list_file_index", { path, includeIgnored }),
    ),
  /** Catalog for the composer `/` picker (workspace `.claude/commands` +
   *  `.claude/skills`, plus the global skill roots of the CLIs the app
   *  drives — Claude home, `$CODEX_HOME/skills` incl. `.system`,
   *  `~/.agents/skills`, Codex plugin cache). Commands and skills are
   *  distinguished by `entry.kind`. */
  listSlashCommands: (path: string) =>
    withGrantRetry(() => invoke<SlashCommandEntry[]>("list_slash_commands", { path })),
};

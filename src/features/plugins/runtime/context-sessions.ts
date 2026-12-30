import type { PluginContext } from "@ccgui/plugin-sdk";
import { registerRuntimeSwitchHooks, registerSessionHooks, registerTurnHooks } from "./hooks";
import { setActiveComposerDraft } from "./composer-draft";
import { addPluginWorkspace, listPluginWorkspaces, openPluginSession } from "./workspace-bridge";
import { createPluginWorktree, removePluginWorktree } from "./worktree-bridge";
import { interruptPluginChatRun, startPluginChatRun } from "./session-run-bridge";
import { registerSessionSource } from "./session-source";
import { runAsPlugin, withAuthorizedHostInvoke } from "./hardening";
import type { ContextScope } from "./context";

export function createLifecycle({ id, backend, requirePermission, track }: ContextScope): Pick<PluginContext, "hooks" | "workspace"> {
  return {
    hooks: {
      registerSessionHooks(hooks) {
        requirePermission("session.lifecycle.read", "register");
        // Snapshot at registration: the runtime dispatches the stored fields,
        // so the checked surface must be what is stored — never the live,
        // plugin-owned object (see registerTurnHooks, where mutation would
        // smuggle beforeTurn past its permission gate).
        return track(registerSessionHooks(id, { ...hooks }));
      },
      registerTurnHooks(hooks) {
        if (hooks.onTurnStarted || hooks.onRuntimeEvent || hooks.afterTurn) {
          requirePermission("runtime.events.read", "register");
        }
        if (hooks.beforeTurn || hooks.onInternalMessage) {
          requirePermission("prompt.contribute.internal", "register");
        }
        return track(registerTurnHooks(id, { ...hooks }));
      },
      registerRuntimeSwitchHooks(hooks) {
        requirePermission("runtime.switch.observe", "register");
        return track(registerRuntimeSwitchHooks(id, { ...hooks }));
      },
    },
    workspace: {
      async getMetadata() {
        requirePermission("workspace.metadata.read");
        return withAuthorizedHostInvoke(() => backend.workspaceMetadata(id));
      },
    },
  };
}

export function createWorkspaceActions({ id, requirePermission }: ContextScope): Pick<PluginContext, "composer" | "workspaces" | "worktrees"> {
  return {
    composer: {
      setDraft(text) {
        requirePermission("composer:draft");
        setActiveComposerDraft(id, text);
      },
    },
    workspaces: {
      add(path, meta) {
        requirePermission("host:workspace");
        // meta 带 wsl 键 = 远程工作区(会话流量经 ssh 导向插件指定主机),
        // 需要独立的 host:workspace:remote 授权;判定在 workspace-bridge。
        return addPluginWorkspace(id, path, meta, () =>
          requirePermission("host:workspace:remote"),
        );
      },
      list() {
        requirePermission("host:workspace");
        // 与 sessions.refresh 同理：经 workspace-bridge 拿侧栏同一份 store，
        // 不在插件侧另开数据源（chat store 依赖链重，也便于单测 mock）。
        return Promise.resolve().then(listPluginWorkspaces);
      },
    },
    worktrees: {
      create(def) {
        requirePermission("host:worktree");
        // 与 workspaces.add 同理：校验失败走 rejection 而不是同步抛，
        // 插件可用 .catch 链式处理；创建本身走宿主 store（见 worktree-bridge）。
        return Promise.resolve().then(() => createPluginWorktree(id, def));
      },
      remove(def) {
        requirePermission("host:worktree");
        // 删除同样走宿主既有的 side-bar 流程：注销登记、清终端会话、
        // 处理目录残留与分支保留原因。
        return Promise.resolve().then(() => removePluginWorktree(id, def));
      },
    },
  };
}

export function createSessions({ id, requirePermission, track }: ContextScope): Pick<PluginContext, "sessions"> {
  return {
    sessions: {
      supportsResume: true,
      selectSession(engine, sessionId, workspacePath) {
        requirePermission("host:session");
        // 契约返回 Promise:校验失败走 rejection 而不是同步抛,与
        // workspaces.add 一致(插件可用 .catch 链式处理)。
        return Promise.resolve().then(() =>
          openPluginSession(id, engine, sessionId, workspacePath),
        );
      },
      refresh() {
        requirePermission("host:session");
        // 插件直写会话数据后的可见性补偿：走与宿主自身重命名/置顶一致的
        // refreshSessions，侧栏与标签页立即反映。动态引入避免与 chat store
        // 的模块环（store → plugins/runtime/session-source）。
        return import("@/features/chat/store").then((m) =>
          m.useChatStore.getState().refreshSessions(),
        );
      },
      setEffort(engine, sessionId, workspacePath, effort) {
        requirePermission("host:session");
        // 校验失败走 rejection（与 selectSession 一致）。store 侧拒绝未知
        // 会话键——错误的 workspacePath 不得经 patchSession 造出幽灵条目。
        return Promise.resolve().then(() =>
          import("@/features/chat/store").then((m) =>
            m.setPluginSessionEffort(engine, sessionId, workspacePath, effort),
          ),
        );
      },
      startRun(def) {
        requirePermission("host:session");
        // 与 workspaces.add 同理：参数/权限失败走 rejection，便于插件链式处理。
        // 真实管线在 session-run-bridge（宿主聊天发送路径，会话可见可停）。
        return Promise.resolve().then(() => startPluginChatRun(id, def));
      },
      interruptRun(def) {
        requirePermission("host:session");
        return Promise.resolve().then(() => interruptPluginChatRun(id, def));
      },
      registerSource(def) {
        requirePermission("host:session", "register");
        // 入口校验:不合规 def 同步抛回插件(登记期 bug 应当即暴露),
        // 否则非函数 list 会在每次会话刷新时才炸,且连累其他源。
        if (
          typeof def?.id !== "string" ||
          !def.id ||
          typeof def.list !== "function"
        ) {
          throw new Error(
            `[plugins] "${id}" sessions.registerSource: def must be { id: non-empty string, list: () => Promise<ExternalSessionRow[]> }`,
          );
        }
        return track(
          registerSessionSource(id, def.id, () => runAsPlugin(def.list)),
        );
      },
    },
  };
}

import { listenEngineEvents, type EngineEventPayload } from "@/lib/events";
import { pluginBus } from "./events";
import { dismissCenterSurfaces } from "@/features/chat/center-surfaces";
import type { ActiveSession } from "@/features/chat/store";

/**
 * 插件发起的「聊天会话轮次」宿主实现（SDK 0.3.18，权限 host:session）。
 *
 * 与 `ctx.agent.start`（插件自有后台轮次，事件只回插件）的分工：
 * 这里把轮次交给宿主聊天管线跑——会话立刻进侧栏（带运行中状态）、打开就是
 * 实时流式输出、聊天里的停止按钮照常可用，插件的模型/强度/渠道选择通过
 * per-tab 覆盖传递（不改用户的全局默认）。
 *
 * 回执：轮次终止时把 `{ runId, sessionId, engine, workspacePath, kind, error }`
 * emit 到 `plugin-run://<pluginId>` 总线话题，插件据此收尾自己的任务表。
 *
 * 独立成模块而不是内联进 context.ts：会话管线依赖链重（chat store / 引擎
 * 事件流），runtime/context 的单测只 mock 本模块（workspace-bridge 同款理由）。
 */

export interface PluginChatRunDef {
  engine: string;
  prompt: string;
  workspacePath: string;
  model?: string | null;
  effort?: string | null;
  providerId?: string | null;
  sessionId?: string | null;
}

export interface PluginChatRunHandle {
  runId: string;
  sessionId: string | null;
}

interface RunRecord {
  pluginId: string;
  engine: string;
  workspacePath: string;
  sessionId: string | null;
}

/** runId → 属主插件与工作区；只在轮次存活期间有记录。 */
const runs = new Map<string, RunRecord>();
const resuming = new Set<string>();

/** 终止事件里的原因文本（data 形状由引擎定义，逐种兜底）。 */
function errorTextOf(event: EngineEventPayload): string | null {
  const data = event.data as unknown;
  if (typeof data === "string" && data) return data;
  if (data && typeof data === "object") {
    for (const key of ["message", "error", "text"] as const) {
      const value = (data as Record<string, unknown>)[key];
      if (typeof value === "string" && value) return value;
    }
  }
  return null;
}

let bridged = false;

/** 一次绑定的引擎事件旁路：只转发属于插件轮次的终态。 */
function ensureRunBridge(): void {
  if (bridged) return;
  bridged = true;
  void listenEngineEvents((events) => {
    for (const event of events) {
      const record = runs.get(event.runId);
      if (!record) continue;
      // 原生 session id 常常不在 spawn 返回里，而是随首个事件 announce。
      // 一学到就转给插件：它的「打开会话」按钮依赖这个 id。
      if (event.sessionId && !record.sessionId) {
        record.sessionId = event.sessionId;
        pluginBus.emit(`plugin-run://${record.pluginId}`, {
          runId: event.runId,
          sessionId: event.sessionId,
          engine: record.engine,
          workspacePath: record.workspacePath,
          kind: "session",
          error: null,
        });
      }
      if (event.kind !== "done" && event.kind !== "error") continue;
      finishPluginRun(event.runId, event.kind, event.sessionId, event.kind === "error" ? errorTextOf(event) : null);
    }
  });
}

function finishPluginRun(runId: string, kind: "done" | "error", sessionId: string | null, error: string | null) {
  const record = runs.get(runId);
  if (!record) return;
  runs.delete(runId);
  pluginBus.emit(`plugin-run://${record.pluginId}`, {
    engine: record.engine, workspacePath: record.workspacePath, runId, sessionId: sessionId ?? record.sessionId, kind, error,
  });
}

function normalizeSessionId(value: string | null | undefined): string | null {
  const sessionId = value == null ? null : value.trim();
  if (sessionId === "") throw new Error("invalid_args: sessionId must be non-empty or null");
  return sessionId;
}

export async function startPluginChatRun(
  pluginId: string,
  def: PluginChatRunDef,
): Promise<PluginChatRunHandle> {
  const engine = def.engine?.trim();
  const prompt = def.prompt?.trim();
  const workspacePath = def.workspacePath?.trim();
  if (!engine) throw new Error(`invalid_args: ${pluginId} sessions.startRun: empty engine`);
  if (!prompt) throw new Error(`invalid_args: ${pluginId} sessions.startRun: empty prompt`);
  if (!workspacePath) {
    throw new Error(`invalid_args: ${pluginId} sessions.startRun: empty workspacePath`);
  }
  const sessionId = normalizeSessionId(def.sessionId);
  ensureRunBridge();

  // 动态引入：chat store 依赖链重，且本模块被 context.ts 静态引用。
  const chat = await import("@/features/chat/store");
  const { settledRuns } = await import("@/features/chat/store/stream");
  const store = chat.useChatStore.getState();
  const resumeKey = sessionId ? `${engine}/${sessionId}` : null;
  if (sessionId) {
    const known = store.sessions.some((session) =>
      session.engine === engine && session.sessionId === sessionId && session.workspacePath === workspacePath,
    );
    if (!known) throw new Error("session_not_found: engine, session and workspace must match an existing session");
    if (store.streamingByKey[resumeKey!] || store.bySession[resumeKey!]?.loading || resuming.has(resumeKey!)) {
      throw new Error("session_busy: the session is already running or loading");
    }
    resuming.add(resumeKey!);
  }
  let target: ActiveSession = {
    engine,
    sessionId,
    workspacePath,
    ...(sessionId ? {} : {
      ...(def.model ? { model: def.model } : {}),
      ...(def.effort ? { effort: def.effort as never } : {}),
      ...(def.providerId ? { provider: def.providerId } : {}),
    }),
  };
  let handle: PluginChatRunHandle | null = null;
  try {
    if (sessionId) {
      dismissCenterSurfaces();
      await store.selectSession(engine, sessionId, workspacePath);
      const current = chat.useChatStore.getState();
      if (current.streamingByKey[resumeKey!] || current.bySession[resumeKey!]?.loading) {
        throw new Error("session_busy: the session is already running or loading");
      }
      const loaded = current.bySession[resumeKey!];
      if (loaded?.error && !loaded.messages.length) throw new Error("session_load_failed: unable to restore session history");
      // 会话内切换的模型只记在标签页上，续接须沿用它，与输入框显示一致。
      target = current.openTabs.find((tab) =>
        tab.engine === engine && tab.sessionId === sessionId && tab.workspacePath === workspacePath,
      ) ?? target;
    }
    // send 走宿主聊天发送路径：会话进侧栏、流式进 bySession、可停。
    await store.send(prompt, [], {
      onStarted: (info) => {
        handle = { ...info, sessionId: info.sessionId ?? sessionId };
        runs.set(info.runId, { pluginId, engine, workspacePath, sessionId: handle.sessionId });
        // started 先于 send 返回发出：插件在 startRun resolve 前就能把轮次
        // 认领到自己的任务上，之后不会漏掉紧跟的 done/error。
        pluginBus.emit(`plugin-run://${pluginId}`, {
          runId: info.runId,
          sessionId: handle.sessionId,
          engine,
          workspacePath,
          kind: "started",
          error: null,
        });
      },
    }, target);
  } catch (error) {
    if (handle) runs.delete((handle as PluginChatRunHandle).runId);
    throw error;
  } finally {
    if (resumeKey) resuming.delete(resumeKey);
  }
  if (!handle) {
    // 理论上不可达：send 成功返回时 onStarted 已经跑过。
    throw new Error(`${pluginId}: host did not report the run identity`);
  }
  // A fast terminal event may precede onStarted. Consume the store's
  // authoritative receipt after legacy run-id adoption and buffered replay.
  const id = (handle as PluginChatRunHandle).runId;
  const terminal = settledRuns.get(id);
  if (terminal) finishPluginRun(id, terminal.kind, terminal.sessionId ?? null, terminal.error ?? null);
  return handle;
}

export async function interruptPluginChatRun(
  pluginId: string,
  def: { engine: string; workspacePath: string; sessionId?: string | null },
): Promise<void> {
  const engine = def.engine?.trim();
  const workspacePath = def.workspacePath?.trim();
  if (!engine || !workspacePath) {
    throw new Error(`invalid_args: ${pluginId} sessions.interruptRun: engine and workspacePath are required`);
  }
  // Ownership gate: the store's interrupt is session-scoped, so forwarding
  // blindly would let any plugin with host:session stop the user's or a
  // sibling plugin's turn. Only a live run this plugin started may be
  // stopped. `sessionId: null` matches any live run of this plugin in the
  // scope because the native id is often announced after startRun resolves.
  const sessionId = normalizeSessionId(def.sessionId);
  const chat = await import("@/features/chat/store");
  const matched = [...runs].filter(
    ([, record]) =>
      record.pluginId === pluginId &&
      record.engine === engine &&
      record.workspacePath === workspacePath &&
      (sessionId === null || record.sessionId === sessionId),
  );
  if (matched.length === 0) {
    throw new Error(
      `${pluginId}: sessions.interruptRun may only stop a run started by this plugin`,
    );
  }
  const store = chat.useChatStore.getState();
  const sessions = new Set<string>();
  const stops: Promise<boolean>[] = [];
  for (const [runId, record] of matched) {
    const target = { engine, workspacePath, sessionId: record.sessionId };
    if (record.sessionId === null) {
      // 待发键由多个轮次共享，只能按已授权的轮次 ID 停止。
      stops.push(store.interrupt(target, runId));
    } else if (!sessions.has(record.sessionId)) {
      sessions.add(record.sessionId);
      stops.push(store.interrupt(target));
    }
  }
  const accepted = await Promise.all(stops);
  if (accepted.some((value) => !value)) throw new Error("run_stop_failed");
}

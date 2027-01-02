import { clearAllSuggestions, clearSessionSuggestion } from "../prompt-suggestions";
import { APP_SETTINGS_CHANGED_EVENT, WEB_BRIDGE_RECONNECTED_EVENT } from "@/lib/settings-events";
import { refreshPromptSuggestions } from "./session-catalog";
import { ipc } from "@/lib/ipc";
import { listenEngineEvents, listenSessionsChanged, listenComputerUseEscape } from "@/lib/events";
import { errorText } from "@/lib/errors";
import { subscribeTauriEvent } from "@/hooks/use-tauri-event";
import { CLI_CONFIG_CHANGED_EVENT } from "@/features/settings/providers";
import { persistTabs, sameTab, sessionKey, type ActiveSession } from "./persistence";
import { cancelRefreshCheck, EMPTY_SESSION, stoppingRuns } from "./stream";
import { codexForkTarget } from "../fork";
import { nextCatalogRevision } from "./selection-persistence";
import { computerUseRuns } from "./computer-use";
import { withoutPendingPlanReviews } from "./plan-review";
import { dropComposerState, isEmptyAttachments } from "./attachments";
import i18n from "@/lib/i18n";
import { clearScopedContributions } from "./lifecycle";
import type { ChatStore } from "./types";
import type { LoadHistoryPage, StoreGet, StoreSet } from "./context";
import { deleteSessionHistory, sameSessionTarget } from "./session-deletion";
import { SessionCatalog } from "./session-catalog";
import { SessionHistory, omitKey } from "./session-history";
import { SubagentStatusRefresh } from "./subagent-status-refresh";
import { handleEngineEvents, interruptingRunTerminals, settleOrphanedRuns, upsertSessionMetaInto } from "./engine-events";

export interface SessionDeps {
  set: StoreSet;
  get: StoreGet;
  loadHistoryPage: LoadHistoryPage;
  /** Module-scope unlisteners (store.ts) init pushes into; HMR dispose runs them. */
  eventTeardowns: Array<() => void>;
  activateTab: (tab: ActiveSession | null) => void;
  removeTab: (
    engine: string,
    sessionId: string | null,
    workspacePath: string,
  ) => void;
  forgetClosedTab: (key: string) => void;
  drainQueue: (key: string) => void;
  markUnseenIfBackground: (key: string) => void;
  /** 一轮结束后的复盘计数钩子（store.ts 接记忆模块）。 */
  turnSettled: (key: string) => void;
}

// Engine events reference the chat store through notifications. Keep their
// runtime imports here and supply only callbacks to the catalog and history.
function subscribeSessionEvents(
  deps: SessionDeps,
  { refreshSubagentStatus, cancelStatusRefresh }: SubagentStatusRefresh,
  changedPlans: Set<string> | null,
) {
  const { set, get, drainQueue, markUnseenIfBackground, turnSettled, eventTeardowns } = deps;
  eventTeardowns.push(
    subscribeTauriEvent(() =>
      listenEngineEvents((events) => {
        if (changedPlans) {
          for (const event of events) {
            if (event.kind === "plan_review" || event.kind === "plan_review_settled") {
              const id = (event.data as { planId?: string } | null)?.planId;
              if (id) changedPlans.add(id);
            }
          }
        }
        handleEngineEvents(events, {
          set,
          get,
          drainQueue,
          markUnseenIfBackground,
          upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
          refreshSessionUsage: (k) => get().refreshSessionUsage(k),
          refreshSubagentStatus: (k) => void refreshSubagentStatus(k),
          cancelSubagentStatusRefresh: cancelStatusRefresh,
          turnSettled,
        });
      }),
    ),
    subscribeTauriEvent(() =>
      listenSessionsChanged(() => void get().refreshSessions()),
    ),
    // Global Esc during a computer-use run: the backend arms that hotkey
    // only while a run is active, so this fires exactly when the user
    // needs the escape hatch out of a machine-driving turn.
    subscribeTauriEvent(() =>
      listenComputerUseEscape(() => {
        // Esc stops all local computer-use runs and no unrelated chat.
        for (const id of computerUseRuns(get())) {
          if (stoppingRuns.has(id) || interruptingRunTerminals.has(id)) continue;
          void get().interrupt(null, id).catch((error) => {
            set({ actionError: errorText(error) });
          });
        }
      }),
    ),
  );
  window.addEventListener(WEB_BRIDGE_RECONNECTED_EVENT, clearAllSuggestions);
  eventTeardowns.push(() =>
    window.removeEventListener(WEB_BRIDGE_RECONNECTED_EVENT, clearAllSuggestions),
  );
  window.addEventListener(APP_SETTINGS_CHANGED_EVENT, refreshPromptSuggestions);
  eventTeardowns.push(() =>
    window.removeEventListener(APP_SETTINGS_CHANGED_EVENT, refreshPromptSuggestions),
  );
  // Settings' CLI enable switch / channel edits: re-filter history and
  // picker options without a restart.
  const onCliConfigChanged = () => void get().refreshEngines();
  window.addEventListener(CLI_CONFIG_CHANGED_EVENT, onCliConfigChanged);
  eventTeardowns.push(() =>
    window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, onCliConfigChanged),
  );
  return () => { changedPlans = null; };
}

function createForkSession({ set, get }: SessionDeps): ChatStore["forkSession"] {
  return async (engine, sessionId, workspacePath, anchor, codexChannel) => {
    const key = sessionKey(engine, sessionId, workspacePath);
    const source = { engine, sessionId, workspacePath };
    if (codexChannel && (anchor || codexForkTarget(get(), source) !== codexChannel)) return;
    // 防重入：分叉是一次"点击即落盘"的 IPC，连点两次会让后端各建一个分支——
    // 各自分配标题编号，用户拿到两条看起来一样的会话。同一来源会话在飞期间，
    // 后续点击直接丢弃；入口据此置灰成"进行中"。
    //
    // 注意范围：`forkingByKey` 是**本窗口**的 store 状态，只挡同一个渲染进程里的
    // 重复点击。局域网网页客户端与桌面端同时分叉时驱动的是同一个进程，由后端把
    // 分叉逐个执行（`fork_session_blocking` 的进程内锁），编号不会撞。仍挡不住的
    // 只有同一个数据目录跑起两个进程（应用没有单实例锁）：编号是「读标题快照 →
    // 之后才写」两步，两个进程之间没有原子性，可能取到同一个 `#N`。
    if (get().forkingByKey[key]) return;
    set((s) => ({ forkingByKey: { ...s.forkingByKey, [key]: true } }));
    try {
      // 后端**点击即落盘**：算切点、写好继承过来的前缀转录本、登记 sessions
      // 行，一次搞定。所以这里拿到 plan 时分支已经是一个真实会话——不需要
      // 再发一条消息才"落地"（惰性落地会让分支窗口在点击后是空的）。
      // 分支标题由**后端**生成（`<来源标题> (fork #N)`）：编号要与已有标题查重，
      // 只有后端知道现有标题；后缀语言中立，所以不必经过 i18n。
      //
      // ⚠️ 这一步单独 try：**只有分叉本身失败**才说"创建分支失败"。下面插页签、
      // 读历史失败时分支其实已经建好了，再套那句话会让用户以为白点了一次。
      let plan;
      try {
        plan = codexChannel
          ? await ipc.forkSession(engine, sessionId, null, codexChannel)
          : await ipc.forkSession(engine, sessionId, anchor ?? null);
      } catch (error) {
        // 说明**是哪件事**失败了：只丢一句原始错误，用户不知道这是分叉出错
        // （可能是定位不到该轮、来源文件被外部改过等）。
        set({ actionError: i18n.t("chat.forkFailed", { reason: errorText(error) }) });
        return;
      }
      // 分支的 `sessions` 行是后端按**来源会话的工作区**写的，页签必须跟着它，
      // 否则来源是从搜索/插件等入口打开、调用方工作区与它不一致时，分支首轮
      // 会以别的 cwd 启动——而引擎按 cwd 解析转录本，`--resume` 可能找不到
      // 刚写好的分支文件。旧后端不返回该字段时回退到调用方工作区。
      const branchWorkspace = plan.workspacePath ?? workspacePath;
      // The branch is already in the catalog. Don't steal focus after the
      // user has moved on while the IPC was pending.
      if (codexChannel && codexForkTarget(get(), source) !== codexChannel) return;
      // 降级要**说出来**：分支已经建好，但链路最后一步（继承原会话的模型 / 思考
      // 档位 / 供应商）有失败项时，分支首轮会用引擎默认值。后端只打日志，打包后
      // 的 GUI 没有控制台，不说用户就永远不知道——他只会觉得"分支怎么换了模型"。
      if (plan.degraded && plan.degraded.length > 0) {
        set({
          actionError: i18n.t("chat.forkDegraded", {
            items: plan.degraded.map((item) => i18n.t(`chat.forkDegradedItem.${item}`)).join("、"),
          }),
        });
      }
      set((s) => {
        const tab: ActiveSession = {
          engine: plan.sourceEngine,
          sessionId: plan.targetSessionId,
          workspacePath: branchWorkspace,
        };
        // 已经开过这个分支就不重复插入（重复点击）。
        const openTabs = s.openTabs.some((t) =>
          sameTab(t, tab.engine, tab.sessionId, branchWorkspace),
        )
          ? s.openTabs
          : [...s.openTabs, tab];
        persistTabs(openTabs, tab);
        const opened = { openTabs, active: tab, activeEngine: tab.engine };
        if (!codexChannel) return opened;
        // The catalog refresh triggered by the fork can arrive after the
        // first send. Pin the confirmed channel before exposing the new tab.
        const branchKey = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
        const revision = nextCatalogRevision();
        // A new edit in the original chat belongs there. Carry only the
        // untouched failed input to the branch, without draining its queue.
        const input = s.bySession[key].codexProviderConflict?.restored;
        const attachments = s.composerAttachments[key];
        const copyDraft = input && s.drafts[key] === input.text &&
          (input.images.length ? attachments?.images === input.images : isEmptyAttachments(attachments)) &&
          !s.drafts[branchKey] && isEmptyAttachments(s.composerAttachments[branchKey]);
        return {
          ...opened,
          ...(copyDraft && { drafts: { ...s.drafts, [branchKey]: input.text } }),
          ...(copyDraft && attachments && {
            composerAttachments: { ...s.composerAttachments, [branchKey]: { ...attachments, error: null } },
          }),
          bySession: {
            ...s.bySession,
            [key]: { ...s.bySession[key], error: null, codexProviderConflict: undefined },
            [branchKey]: {
              ...(s.bySession[branchKey] ?? EMPTY_SESSION),
              activeProvider: codexChannel.providerId,
              providerChoice: { requested: revision, committed: revision },
            },
          },
        };
      });
      // 立刻把继承过来的历史读进时间线：分支页签要**马上**显示分叉点之前的
      // 对话，而不是等用户切走再切回来。会话激活广播由 selectSession 发出
      // （tabs.ts 的 activateTab 也走同一条路径），这里不再补发第二次。
      //
      // 这一步失败时分支已经建好、页签也已插入，所以**不**报"创建分支失败"：
      // 让 `selectSession` 自己的错误通道处理（它会把 error 挂到会话上、界面
      // 显示读取失败并给重试）。这里只留一条日志，便于区分"分叉没成功"和
      // "分叉成功但历史没读进来"。
      try {
        await get().selectSession(plan.sourceEngine, plan.targetSessionId, branchWorkspace);
      } catch (error) {
        console.error("[fork] 分支已创建，但读取历史失败", error);
      }
    } finally {
      // 失败也要清，否则入口会永远停在"进行中"。
      set((s) => {
        const forkingByKey = { ...s.forkingByKey };
        delete forkingByKey[key];
        return { forkingByKey };
      });
    }
  };
}

function createArchiveSession({ set, get, forgetClosedTab }: SessionDeps): ChatStore["archiveSession"] {
  return async (session) => {
    const { engine, sessionId, workspacePath } = session;
    const key = sessionKey(engine, sessionId, workspacePath);
    if (get().sessions.some((row) => row.engine === engine && row.sessionId === sessionId && !sameSessionTarget(row, session))) {
      set({ actionError: i18n.t("chat.exportMarkdown.sourceError") });
      return;
    }
    if (get().streamingByKey[key]) {
      set({ actionError: i18n.t("chat.archiveRunning") });
      return;
    }
    try {
      await ipc.archiveSession(session);
      clearSessionSuggestion(key);
      cancelRefreshCheck(key);
    } catch (error) {
      set({ actionError: errorText(error) });
      return;
    }
    set((s) => {
      const bySession = { ...s.bySession };
      const drafts = { ...s.drafts };
      delete bySession[key];
      delete drafts[key];
      return {
        sessions: s.sessions.filter(
          (item) => !(item.engine === engine && item.sessionId === sessionId),
        ),
        archivedSessionKeys: { ...s.archivedSessionKeys, [key]: true },
        bySession,
        pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, [key]),
        drafts,
        ...dropComposerState(s, [key]),
        unseen: omitKey(s.unseen, key),
        actionError: null,
      };
    });
    forgetClosedTab(key);
    const tab = get().openTabs.find(
      (item) => item.engine === engine && item.sessionId === sessionId,
    );
    if (tab) get().closeTab(engine, sessionId, tab.workspacePath);
    else clearScopedContributions(set, engine, sessionId, workspacePath);
  };
}

function createDeleteSession({ set, get, forgetClosedTab, removeTab }: SessionDeps): ChatStore["deleteSession"] {
  return async (engine, sessionId, confirmed) => {
    const candidates = get().sessions.filter((x) => x.engine === engine && x.sessionId === sessionId);
    const meta = candidates[0];
    if (candidates.length > 1 || (confirmed && (!meta || !sameSessionTarget(meta, confirmed)))) {
      set({ actionError: i18n.t("chat.sessionDeleteTargetChanged") });
      return;
    }
    try {
      if (meta) await deleteSessionHistory(meta, i18n.t);
      else await ipc.deleteSession(engine, sessionId); // Locally created, not yet indexed.
    } catch (error) {
      set({ actionError: errorText(error) });
      return;
    }
    set({ actionError: null });
    const key = sessionKey(engine, sessionId, "");
    cancelRefreshCheck(key);
    clearSessionSuggestion(key);
    const tab = get().openTabs.find(
      (t) => t.engine === engine && t.sessionId === sessionId,
    );
    // The session is gone: its remembered contributions go with it.
    clearScopedContributions(set, engine, sessionId, "");
    set((s) => {
      // Permanent delete: the cached session state is dead weight.
      const bySession = { ...s.bySession };
      const drafts = { ...s.drafts };
      const streamingByKey = { ...s.streamingByKey };
      const retryingByKey = { ...s.retryingByKey };
      delete bySession[key];
      delete drafts[key];
      // Deleting a running session must clear its flat-map flags too:
      // nothing re-scans a deleted key later (archive is swept by
      // refreshSessions; a delete is gone for good).
      delete streamingByKey[key];
      delete retryingByKey[key];
      return {
        sessions: s.sessions.filter(
          (x) => !(x.engine === engine && x.sessionId === sessionId),
        ),
        bySession,
        pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, [key]),
        drafts,
        ...dropComposerState(s, [key]),
        streamingByKey,
        retryingByKey,
        unseen: omitKey(s.unseen, key),
      };
    });
    // The closed-tab reopen cache must not keep the dead key either.
    forgetClosedTab(key);
    if (tab) {
      // removeTab activates the neighboring tab when the deleted one was active.
      removeTab(engine, sessionId, tab.workspacePath);
    } else {
      set((s) => ({
        active:
          s.active?.sessionId === sessionId && s.active.engine === engine
            ? null
            : s.active,
      }));
    }
  };
}

/**
 * Session lifecycle: init/refresh of the session/engine catalogs, history
 * paging, and sidebar session ops (archive/delete/pin/rename).
 */
export function createSessionActions(
  deps: SessionDeps,
): Pick<
  ChatStore,
  | "init"
  | "refreshSessions"
  | "refreshEngines"
  | "selectSession"
  | "refreshSubagentStatus"
  | "cancelSubagentStatusRefresh"
  | "reloadSession"
  | "forkSession"
  | "loadEarlier"
  | "archiveSession"
  | "deleteSession"
  | "pinSession"
  | "renameSession"
> {
  const { set, get } = deps;
  const status = new SubagentStatusRefresh(deps);
  const catalog = new SessionCatalog(deps, (plans) => subscribeSessionEvents(deps, status, plans));
  const history = new SessionHistory(deps, status, {
    isInterrupting: (id) => interruptingRunTerminals.has(id),
    settleOrphanedRuns: (setState, orphaned) => settleOrphanedRuns(setState, orphaned),
  });

  return {
    init: catalog.init,
    refreshSessions: catalog.refreshSessions,
    refreshEngines: catalog.refreshEngines,
    selectSession: history.selectSession,
    refreshSubagentStatus: status.refreshSubagentStatus,
    cancelSubagentStatusRefresh: status.cancelStatusRefresh,
    reloadSession: history.reloadSession,
    forkSession: createForkSession(deps),
    loadEarlier: history.loadEarlier,
    archiveSession: createArchiveSession(deps),
    deleteSession: createDeleteSession(deps),
    pinSession: async (engine, sessionId, pinned) => {
      try {
        await ipc.pinSession(engine, sessionId, pinned);
        await get().refreshSessions();
        set({ actionError: null });
      } catch (error) {
        set({ actionError: errorText(error) });
      }
    },

    renameSession: async (engine, sessionId, title) => {
      try {
        await ipc.renameSession(engine, sessionId, title);
        await get().refreshSessions();
        set({ actionError: null });
      } catch (error) {
        set({ actionError: errorText(error) });
      }
    },
  };
}

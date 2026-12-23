import { supportsPersistent } from "../persistent";
import { isPseudoProvider } from "@/features/settings/providers";
import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { newId } from "@/lib/id";
import i18n from "@/lib/i18n";
import {
  dedupeTabs,
  persistTabs,
  sameTab,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import {
  EMPTY_SESSION,
  type QueuedMessage,
  applyPendingStream,
  cancelPendingQuestions,
  drainPending,
  moveSessionFlag,
  cancelRefreshCheck,
  stoppingRuns,
  patchSession,
  resolveLaunchModel,
  resolveSessionEffort,
  resolveSessionProvider,
  routeRun,
  routedRunsFor,
  rememberSettledRun,
  runRouting,
  settledRuns,
  setSessionFlag,
  settleLiveRows,
  trackUnackedSend,
  untrackRun,
} from "./stream";
import { mergeUsage, parseUsage } from "../usage";
import { EMPTY_ATTACHMENTS, mergeAttachments, moveComposerState, resolveAttachmentKey } from "./attachments";
import {
  bindRunLifecycle,
  finishRunLifecycle,
  handleEngineEvents,
  interruptingRunTerminals,
  type ChatEngineEvent,
  type EngineEventDeps,
  dropRunUsage,
  firstLineTitle,
  optimisticMeta,
  patchGrantBySeq,
  registerPendingRunLifecycle,
  replayBufferedEngineEvents,
  replayUnclaimedEvents,
  rememberModelForRun,
  rememberEffortForRun,
  patchQuestionByRequestId,
  reapOrphanedRuns,
  rememberProviderForRun,
  upsertSessionMetaInto,
} from "./engine-events";
import { ASK_OTHER_OPTION, askLoops, beginAskSubmit, revertAskSubmit } from "./ask-loop";
import { ownsComputerUse, releaseComputerUseIfIdle, setComputerUseShortcut } from "./computer-use";
import { computerUseRefusalKey } from "../computer-use";
import type { SendOptions } from "./types";
import { movePendingPlanReviews, patchPlanReview, planReviewsIn, updatePendingPlanReviews } from "./plan-review";
import { effectivePermission, rememberCodexPermission, restoreCodexPermission, tabPermission } from "./permissions";
import {
  buildBotBlock,
  hasAgentBlock,
} from "../components/agent-block";
import {
  clearSelectedBot,
  freezeSelectedBotBlock,
  getSelectedBot,
  migrateSelectedBot,
} from "@/features/bots/selected-bot";
import { buildBotPromptBlock } from "@/features/bots/bot-block";
import { engineSupportsMemory } from "@/features/bots/memory";
import { botById } from "@/features/bots/bot-store";
import { assembleBotPrompt, builtInBotShell } from "@/features/bots/bot-prompt";
import { appendCommittedRows } from "./session-utils";
import {
  prepareSessionContributions,
  sessionContributionScope,
} from "./session-contributions";
import {
  adoptNativeContributions,
  sessionLifecycleBase,
  workspaceMetadata,
} from "./lifecycle";
import {
  collectBeforeTurnContributions,
  confirmPromptContributions,
  dispatchAfterSwitch,
  dispatchSessionCreated,
  dispatchTurnStarted,
  isInternalMessageCaptureActive,
  runBeforeSwitch,
} from "@/features/plugins/runtime/hooks";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { sessionSelection } from "./selection";
import type { RuntimeSwitchEvent } from "@ccgui/plugin-sdk";
import type { ChatStore } from "./types";
import type {
  LoadHistoryPage,
  StoreGet,
  StoreSet,
  StoreSubscribe,
} from "./context";

/**
 * Messaging: sending prompts (optimistic turn, native-id adoption, queue
 * drain), the message queue, interrupt, grant/question replies, compaction,
 * and the post-turn usage refresh. drainQueue and markUnseenIfBackground are
 * returned alongside the actions — init wires them into engine-event handling.
 */

export interface MessagingDeps {
  set: StoreSet;
  get: StoreGet;
  loadHistoryPage: LoadHistoryPage;
  subscribe: StoreSubscribe;
}

/** 会话 key：调用方给了目标就用它，否则回退到当前激活会话。
 *  分屏后每个格子都有自己的输入框与队列，不能再无脑用全局 active。 */
function keyOfTarget(
  target: ActiveSession | null | undefined,
  active: ActiveSession | null,
): string {
  const session = target ?? active;
  return session
    ? sessionKey(session.engine, session.sessionId, session.workspacePath)
    : "";
}

/** 已经算好 key 的调用点直接用 key，没给就回退到激活会话。 */
function resolveKey(key: string | undefined, active: ActiveSession | null): string {
  return key ?? keyOfTarget(null, active);
}

/** The one answer value a question card sends. A multi-select pick arrives as
 * labels and travels as the text the CLI's free-form editor would have given. */
function answerText(answers: Record<string, string | string[]>): string {
  const value = Object.values(answers)[0];
  return Array.isArray(value) ? value.join(", ") : value ?? "";
}

export function createMessagingActions(
  deps: MessagingDeps,
): Pick<
  ChatStore,
  | "send"
  | "respondToGrant"
  | "respondToToolPermission"
  | "respondToPlanReview"
  | "resumePlanReview"
  | "respondToQuestion"
  | "resendLastUser"
  | "queueMessage"
  | "removeQueued"
  | "moveQueued"
  | "clearQueue"
  | "sendQueuedNow"
  | "interrupt"
  | "compactContext"
  | "refreshSessionUsage"
> & {
  /** After a turn ends, send the oldest queued message for that session. */
  drainQueue: (key: string) => void;
  cancelPreparing: (matches: (tab: ActiveSession) => boolean) => void;
  onQueueSelection: (state: ChatStore, previous: ChatStore) => void;
  onPermissionTransition: (tab: ActiveSession, permission: string) => void;
  /** Flag a finished background session for the sidebar's unseen dot. */
  markUnseenIfBackground: (key: string) => void;
} {
  const { set, get, loadHistoryPage, subscribe } = deps;
  // A replacement turn can reset the session's shared interrupted flag.
  // Keep cancellation attached to the send waiting on hooks or its ACK.
  type PendingSend = { cancelled: boolean; runId: string; restoreUnsent?: () => void; release?: () => void };
  const pendingSends = new Map<string, PendingSend>();
  type Launch = { target: ActiveSession; discarded: boolean; revoked?: boolean; cancel?: () => void };
  const launches = new Set<Launch>();
  // 授权只属于本地这条用户消息，历史记录和别的客户端不能赋予重发权限。
  const computerUseRows = new WeakSet<object>();
  const origins = new WeakMap<object, NonNullable<QueuedMessage["source"]>>();
  const preparing = new Map<string, QueuedMessage>();
  type QueueSource = NonNullable<QueuedMessage["source"]>;
  type StopRequest = { currentKey: () => string | null; source?: QueueSource; valid: boolean };
  const stops = new Set<StopRequest>();
  const checkingQueue = new Map<string, { source: QueueSource; valid: boolean }>();

  function pendingStop(key: string) {
    for (const stop of stops) if (stop.currentKey() === key) return stop;
  }

  function pauseQueue(key: string, changed: (source: QueueSource) => boolean) {
    const stop = pendingStop(key);
    if (stop?.source && changed(stop.source)) stop.valid = false;
    const checking = checkingQueue.get(key);
    if (checking && changed(checking.source)) checking.valid = false;
    const current = get().bySession[key]?.queue;
    if (!current?.length) return;
    let paused = false;
    const queue = current.map(item => {
      if (item.manualOnly || !item.source || !changed(item.source)) return item;
      paused = true;
      return { ...item, manualOnly: true };
    });
    if (paused) patchSession(set, key, { queue });
  }

  function sourcePermissions(tab: ActiveSession) {
    const { permission } = get();
    const visible = tabPermission(tab.engine, tab, permission);
    // A deleted permission record cannot authorize full access from an old tab.
    const fallback = tab.engine === "codex" && tab.sessionId && visible === "bypass"
      ? { ...tab, permission: "auto" as const } : tab;
    const saved = tabPermission(tab.engine, restoreCodexPermission(fallback), permission);
    return { visible, saved };
  }

  function origin(tab: ActiveSession) {
    const { engine, workspacePath } = tab;
    const state = get();
    // Until the other window's change is visible, honor read-only in either
    // window and require both selections to agree on full access.
    const { visible, saved } = sourcePermissions(tab);
    const selected = visible === "manual" || saved === "bypass" ? visible : saved;
    return { engine, workspacePath, permission: effectivePermission(state.engines, engine, selected) };
  }

  function sourceTab(key: string, source?: QueuedMessage["source"]) {
    const state = get();
    const candidates = state.openTabs.filter(t => sessionKey(t.engine, t.sessionId, t.workspacePath) === key);
    const tab = source
      ? candidates.find(t => t.engine === source.engine && t.workspacePath === source.workspacePath)
      : candidates.length === 1 ? candidates[0] : undefined;
    if (!tab || !source) return tab;
    const { visible, saved } = sourcePermissions(tab);
    return saved === visible && effectivePermission(state.engines, tab.engine, saved) === source.permission
      ? tab : undefined;
  }
  const replayDeps: EngineEventDeps = {
    set, get, drainQueue, markUnseenIfBackground,
    upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
    refreshSessionUsage: (sessionKey) => get().refreshSessionUsage(sessionKey),
  };
  // A replacement can reset the shared interrupted flag. Track cancellation per send.

  /**
   * Send a prompt to a specific tab. Unlike the public `send` action this is
   * not bound to the active session, so the queue can drain on a background
   * tab after its turn finishes there.
   */
  async function sendPrompt(
    target: ActiveSession,
    prompt: string,
    images: string[],
    options?: SendOptions,
    queueLaunch?: { item: QueuedMessage; valid: boolean },
  ) {
    const launch: Launch = { target, discarded: false };
    launches.add(launch);
    try {
      await preparePrompt(launch, prompt, images, options, queueLaunch);
    } finally {
      launches.delete(launch);
    }
  }

  async function preparePrompt(
    launch: Launch,
    prompt: string,
    images: string[],
    options?: SendOptions,
    queueLaunch?: { item: QueuedMessage; valid: boolean },
  ) {
    const { target } = launch;
    const queued = queueLaunch?.item;
    if (!prompt.trim() && images.length === 0) return;
    const composerText = prompt;
    const state = get();
    const pluginNew = Boolean(options?.onStarted && target.sessionId === null && target.engine === "codex");
    const open = state.openTabs.find(candidate =>
      sameTab(candidate, target.engine, target.sessionId, target.workspacePath));
    const tab = pluginNew ? target : open ?? target;
    const engine = tab.engine;
    const draftKey = sessionKey(engine, tab.sessionId, tab.workspacePath);
    const key = pluginNew ? "plugin:" + newId() : draftKey;
    const permission = pluginNew ? "auto" : origin(tab).permission;
    const submitted = { engine, workspacePath: tab.workspacePath, permission };
    function fullAccessRevoked() {
      if (queueLaunch || engine !== "codex" || !tab.sessionId || permission !== "bypass") return false;
      if (launch.revoked) return true;
      // Storage may be newer than the tab while another window's event is pending.
      const local = get().openTabs.find(candidate => sameTab(candidate, engine, tab.sessionId, tab.workspacePath));
      return (local ?? tab).permission === "bypass" && origin(tab).permission !== "bypass";
    }
    const initial = pluginNew ? undefined : state.bySession[key];
    const model = resolveLaunchModel(tab, initial, state.models[engine]) || null;
    const effort = resolveSessionEffort(tab, initial, state.efforts[engine]) ?? null;
    const provider = resolveSessionProvider(tab, initial, state.providers[engine]) ?? null;
    // A pinned bot's assembled prompt rides along as a tail block the
    // transcript keeps (the bubble strips it back out for display). Slash
    // prompts ("/compact") never get it, and a re-sent committed message
    // already carries its block, so re-injecting would duplicate it.
    //
    // The block is frozen on first send: the rest of this session reuses that
    // exact text, so editing the bot mid-conversation cannot change a prompt
    // the model has already been primed with (and the prefix cache holds).
    const selectedBot = pluginNew ? null : getSelectedBot(tab.workspacePath, tab.sessionId);
    // 记忆工具每次发送都要重新挂载（每次发送都是一个新进程）；冻结的只是
    // 提示词。能挂的条件：选中了自定义 Bot、它开着记忆、这个引擎支持 MCP。
    const pinnedBot = selectedBot ? botById(selectedBot.id) : null;
    const memoryToolAvailable =
      pinnedBot !== null &&
      pinnedBot.memory.enabled !== false &&
      engineSupportsMemory(get().engines, tab.engine);
    // Built-in resolve failures are re-flagged after the optimistic-turn
    // patch below (which resets `error` for the new turn).
    let agentResolveError: string | null = null;
    let resolvedBlock: string | undefined;
    if (selectedBot && !prompt.startsWith("/") && !hasAgentBlock(prompt)) {
      if (selectedBot.block) {
        prompt += `\n\n${selectedBot.block}`;
      } else if (selectedBot.source === "builtIn") {
        // Built-in picks store no prompt: resolve the current catalog prompt
        // at send time. A since-disabled catalog entry fails the resolve —
        // drop the stale pin, surface the session error banner, and still
        // send the bare text.
        try {
          const resolved = await ipc.resolveEnabledBuiltInAgent(selectedBot.id);
          const block = buildBotBlock({
            name: resolved.name,
            icon: resolved.icon ?? undefined,
            body: assembleBotPrompt({
              bot: builtInBotShell(resolved.name, resolved.prompt),
            }).text,
          });
          resolvedBlock = block;
          prompt += `\n\n${block}`;
        } catch {
          agentResolveError = i18n.t("chat.agentUnavailable");
        }
      } else {
        const bot = botById(selectedBot.id);
        if (bot) {
          try {
            resolvedBlock = await buildBotPromptBlock(bot, { memoryToolAvailable });
          } catch (error) {
            if (!queued) throw error;
            if (preparing.get(key) === queued) {
              preparing.delete(key);
              const session = get().bySession[key];
              if (session?.queue[0] === queued) {
                patchSession(set, key, {
                  error: errorText(error), queue: [{ ...queued, manualOnly: true }, ...session.queue.slice(1)],
                });
              } else drainQueue(key);
            }
            return;
          }
          const block = resolvedBlock;
          prompt += `\n\n${block}`;
        } else {
          // The bot was deleted between picking and sending. Say so instead
          // of silently sending a bare prompt the user did not ask for.
          agentResolveError = i18n.t("chat.botUnavailable");
        }
      }
    }
    if (launch.discarded) {
      if (preparing.get(key) === queued) preparing.delete(key);
      if (options?.onStarted) throw new Error("CCGUI_FOLLOWUP_CHANGED");
      return;
    }
    if (queued) {
      const current = get().bySession[key];
      if (preparing.get(key) !== queued) return;
      preparing.delete(key);
      if (!current || current.streaming || current.interrupted || current.queue[0] !== queued) {
        if (current && !current.streaming && !current.interrupted && current.queue[0] !== queued) drainQueue(key);
        return;
      }
      if (!queueLaunch.valid || !sourceTab(key, queued.source)) {
        patchSession(set, key, {
          queue: [{ ...queued, manualOnly: true }, ...current.queue.slice(1)], error: i18n.t("chat.queuePaused"),
        });
        return;
      }
    }
    if (options?.onStarted && tab.sessionId && (get().streamingByKey[key] || get().bySession[key]?.loading)) {
      throw new Error("session_busy: the session is already running or loading");
    }
    if (resolvedBlock) freezeSelectedBotBlock(tab.workspacePath, tab.sessionId, resolvedBlock);
    if (agentResolveError) clearSelectedBot(tab.workspacePath, tab.sessionId);
    // Computer use asks for the driver; a web-access client or an engine
    // without an MCP-mount path would run the prompt text-only while the user
    // believes the machine is under agent control. Refuse loudly instead of
    // downgrading silently.
    const cuaRefusal = options?.computerUse
      ? computerUseRefusalKey(get().engines, engine)
      : null;
    if (cuaRefusal) {
      patchSession(set, key, {
        error: i18n.t(cuaRefusal),
        ...(queued ? { queue: [{ ...queued, blocked: true }, ...get().bySession[key].queue.slice(1)] } : {}),
      });
      return;
    }
    if (queued) patchSession(set, key, { queue: get().bySession[key].queue.slice(1) });
    // Resolve BEFORE the optimistic rows land: the patch below writes
    // requestedModel, and a resolver reading it afterwards would see its own
    // write instead of the session's own record.
    // The session's own model, not the engine default: continuing a
    // conversation keeps running the model that conversation uses. Only the
    // request side is read here — what the engine reported running is response
    // evidence and must never become the next `--model` (#1554).
    const hookRunId = newId();
    const pendingSend: PendingSend = { cancelled: false, runId: hookRunId };
    pendingSends.set(key, pendingSend);
    const releaseUnacked = trackUnackedSend(key, hookRunId);
    launch.cancel = () => {
      if (pendingSends.get(key) !== pendingSend) return;
      pendingSend.cancelled = true;
      pendingSends.delete(key);
      releaseUnacked();
      if (get().bySession[key]) {
        set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, key, false) }));
        patchSession(set, key, { streaming: false, compaction: null, activeComputerUse: false, computerUseRunId: undefined });
      }
    };
    // A removed tab may already have reopened with the same id and permission.
    // Once the original selection is lost, only a manual send can resume it.
    function pauseInvalidQueue(optimisticRow?: object) {
      if (!queueLaunch || pendingSend.cancelled || pendingSends.get(key) !== pendingSend ||
          (queueLaunch.valid && sourceTab(key, submitted))) return false;
      pendingSends.delete(key);
      releaseUnacked();
      set(s => {
        const current = s.bySession[key];
        if (!current) return {};
        const head = { ...queueLaunch.item, source: submitted, manualOnly: true };
        return {
          streamingByKey: setSessionFlag(s.streamingByKey, key, false),
          bySession: {
            ...s.bySession,
            [key]: {
              ...current, streaming: false, turnStartedAt: null, error: i18n.t("chat.queuePaused"),
              queue: [head, ...current.queue],
              ...(optimisticRow && {
                messages: current.messages.filter(row => row !== optimisticRow),
                activeComputerUse: false, computerUseRunId: undefined,
              }),
            },
          },
        };
      });
      return true;
    }
    if (engine === "codex" && effort === "persistent") {
      // Until validation succeeds the prompt has neither a transcript row nor a run.
      pendingSend.release = releaseUnacked;
      pendingSend.restoreUnsent = () => {
        if (options?.onStarted || options?.nativeCompact) return;
        const current = get();
        const queue = current.bySession[key]?.queue ?? [];
        if (queued || queue.length || current.drafts[key] || current.composerAttachments[key]?.images.length) {
          const head = queued ?? {
            id: newId(), text: composerText, source: submitted, images, queuedAt: Date.now(),
            computerUse: options?.computerUse === true,
          };
          const restored = pendingSend.cancelled || !sourceTab(key, submitted)
            ? { ...head, source: submitted, manualOnly: true } : head;
          patchSession(set, key, { queue: [restored, ...queue] });
        } else {
          current.setDraft(key, options?.computerUse ? "/ccgui-cua " + composerText : composerText);
          if (images.length) current.setComposerAttachments(key, { images, previews: {}, error: null });
        }
      };
      // Keep Stop available without committing a message or starting plugin hooks.
      set(s => ({
        streamingByKey: setSessionFlag(s.streamingByKey, key, true),
        bySession: {
          ...s.bySession,
          [key]: { ...(s.bySession[key] ?? EMPTY_SESSION), streaming: true, interrupted: false, error: null },
        },
      }));
      let failure: string | null = null;
      try {
        const catalog = await ipc.listEngineModels(engine, tab.workspacePath, true);
        if (!catalog.authoritative) {
          failure = i18n.t("chat.effortCatalogFailed", { reason: "" });
        } else if (!model || !supportsPersistent(catalog.supportedReasoningEfforts, model)) {
          failure = i18n.t("chat.effortPersistentUnavailable");
        } else if (!pendingSend.cancelled && provider && !isPseudoProvider(provider)) {
          const configured = (await ipc.getCliConfig())?.codex?.providers;
          if (configured && !Object.hasOwn(configured, provider)) failure = i18n.t("chat.queueProviderMissing");
        }
      } catch (error) {
        failure = i18n.t("chat.effortCatalogFailed", { reason: errorText(error) });
      }
      if (launch.discarded && options?.onStarted) throw new Error("CCGUI_FOLLOWUP_CHANGED");
      if (pauseInvalidQueue()) return;
      if (fullAccessRevoked()) failure = i18n.t("chat.fullAccessRevoked");
      if (pendingSend.cancelled || failure) {
        releaseUnacked();
        if (pendingSends.get(key) === pendingSend) pendingSends.delete(key);
      }
      if (pendingSend.cancelled) return;
      if (failure) {
        set(s => {
          const current = s.bySession[key] ?? EMPTY_SESSION;
          return {
            streamingByKey: setSessionFlag(s.streamingByKey, key, false),
            bySession: {
              ...s.bySession,
              [key]: {
                ...current, streaming: false, error: failure,
              },
            },
          };
        });
        if (options?.onStarted || options?.nativeCompact) throw new Error(failure);
        pendingSend.restoreUnsent();
        return;
      }
      pendingSend.restoreUnsent = undefined;
      pendingSend.release = undefined;
    }
    const nextEffort = get().bySession[key]?.nextEffort;
    // Remember what this session runs, spelled as the picker spells it: the
    // engine's own transcript keeps only the bare model name, so this record
    // is what a restart or another client reads back (see
    // ipc.rememberSessionModel). A brand-new session has no id yet — its
    // `session` event carries the model instead.
    if (model) {
      if (tab.sessionId) {
        void ipc
          .rememberSessionModel(engine, tab.sessionId, model)
          .catch(() => {});
      } else {
        rememberModelForRun(key, model);
      }
    }
    // Remember the level the way the model is remembered: the picker follows
    // the session, so a reopened session — here, in another window, or on the
    // phone — keeps running the level it ran instead of the engine default.
    if (effort) {
      if (tab.sessionId) {
        void ipc
          .rememberSessionEffort?.(engine, tab.sessionId, nextEffort ?? effort)
          ?.catch(() => {});
      } else {
        rememberEffortForRun(key, effort);
      }
    }

    const currentProvider = resolveSessionProvider(tab, get().bySession[key], get().providers[engine]) ?? null;
    if (provider && currentProvider === provider) {
      if (tab.sessionId) {
        void ipc
          .rememberSessionProvider?.(engine, tab.sessionId, provider)
          ?.catch(() => {});
      } else {
        rememberProviderForRun(key, provider);
      }
    }
    // Optimistic user message.
    const workspace = workspaceMetadata(get().workspaces, tab.workspacePath);
    const priorRoutes = new Set(routedRunsFor(key));
    // Optimistic user message, right away: the hooks below can take up to
    // their timeout, and the turn must be visible (and stoppable) meanwhile.
    set((s) => ({
      streamingByKey: setSessionFlag(s.streamingByKey, key, true),
    }));
    const timeline = get().bySession[key];
    appendCommittedRows(
      set,
      key,
      [
        {
          role: "user",
          text: prompt,
          ts: new Date().toISOString(),
          images: images.length ? [...images] : undefined,
        },
      ],
      {
        streaming: true,
        observedTurn: undefined,
        pluginLaunch: pluginNew,
        closedDraft: timeline?.streaming ? timeline.closedDraft : undefined,
        error: null,
        deliveryUncertain: false,
        interrupted: false,
        turnStartedAt: Date.now(),
        activeModel: model,
        // The launch record: this is what the next send starts from.
        requestedModel: model,
        activeEffort: effort,
        nextEffort: nextEffort === effort ? undefined : nextEffort,
        activeProvider: currentProvider,
        // Only the current local launch owns the stop shortcut.
        activeComputerUse: options?.computerUse === true,
        computerUseRunId: options?.computerUse ? hookRunId : undefined,
        // The tail indicator counts this reply, not the one before it.
        turnUsage: null,
        // The check belongs to this run: the launch event reopens it.
        responseCheck: null,
      },
    );
    const optimisticRow = get().bySession[key]?.messages.at(-1);
    if (optimisticRow) origins.set(optimisticRow, submitted);
    if (optimisticRow && options?.computerUse) computerUseRows.add(optimisticRow);
    // Only the original row belongs to this request. An automatic reply or a
    // newly drained queue item may already follow it when the rejection lands.
    function withdrawUnsent(target: string) {
      if (pendingSend.cancelled || !optimisticRow) return;
      const state = get();
      const session = state.bySession[target];
      if (!session?.messages.includes(optimisticRow)) return;
      patchSession(set, target, {
        messages: session.messages.filter(row => row !== optimisticRow),
        ...(session.messages.findLast(row => row.role === "user") === optimisticRow && {
          activeComputerUse: false, computerUseRunId: undefined,
        }),
      });
      if (options?.onStarted) return; // Host prompts never belong to the composer.
      state.setDraft(target, [composerText, state.drafts[target]].filter(Boolean).join("\n"));
      if (images.length) {
        state.setComposerAttachments(target, mergeAttachments(
          { ...EMPTY_ATTACHMENTS, images }, state.composerAttachments[target] ?? EMPTY_ATTACHMENTS,
        ));
      }
    }

    function abandonedDuringPreparation() {
      if (pauseInvalidQueue(optimisticRow)) return true;
      if (!pendingSend.cancelled && pendingSends.get(key) === pendingSend) {
        if (!fullAccessRevoked()) return false;
        pendingSends.delete(key);
        set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, key, false) }));
        patchSession(set, key, {
          streaming: false, turnStartedAt: null, compaction: null, error: i18n.t("chat.fullAccessRevoked"),
        });
      }
      releaseUnacked();
      withdrawUnsent(key);
      if (options?.onStarted) throw new Error("CCGUI_FOLLOWUP_CHANGED");
      return true;
    }
    // A pending switch prepares its handoff in beforeSwitch, which must run
    // before the turn's contributions are collected so the first target turn
    // carries the handoff (and not the second one).
    const pendingSwitch = get().pendingRuntimeSwitch;
    let switchEvent: RuntimeSwitchEvent | null = null;
    if (
      !pluginNew && pendingSwitch &&
      pendingSwitch.targetEngine === engine &&
      pendingSwitch.workspacePath === tab.workspacePath
    ) {
      switchEvent = {
        switchId: hookRunId,
        sourceEngine: pendingSwitch.sourceEngine,
        targetEngine: pendingSwitch.targetEngine,
        sourceSessionId: pendingSwitch.sourceSessionId,
        targetSessionId: tab.sessionId,
        workspace,
        occurredAt: new Date().toISOString(),
      };
      await runBeforeSwitch(switchEvent);
      if (abandonedDuringPreparation()) return;
    }
    const scope = sessionContributionScope(engine, pluginNew ? key : tab.sessionId, tab.workspacePath);
    const beforeTurn = await collectBeforeTurnContributions({
      runId: hookRunId,
      turnId: hookRunId,
      engine,
      sessionId: tab.sessionId,
      workspace,
      occurredAt: new Date().toISOString(),
    });
    if (abandonedDuringPreparation()) return;
    // Once dispatch begins, only the engine can confirm cancellation.
    launches.delete(launch);
    // Retire old owners and withdraw their native-history instructions once.
    const prepared = prepareSessionContributions(
      get().sessionContributions,
      scope,
      beforeTurn.promptContributions,
      tab.sessionId !== null,
    );
    if (prepared.next) set({ sessionContributions: prepared.next });
    const promptContributions = prepared.promptContributions;
    // Register the run lifecycle BEFORE the send: a fast engine's
    // session/delta/done events may outrun the send result, and unregistered
    // events would lose their runtime and afterTurn delivery.
    const lifecycle = {
      turnId: hookRunId,
      engine,
      sessionId: tab.sessionId,
      workspace,
      captures: beforeTurn.internalMessageCaptures.filter(isInternalMessageCaptureActive),
      priorTurnSettled: false,
    };
    const settleLaunch = registerPendingRunLifecycle(hookRunId, lifecycle);
    // Refresh independently: a slow history read must not delay sending or Stop.
    void get().refreshSessionUsage(key);
    // Stop and early events must address the same lifecycle registered above.
    const requestedRunId = hookRunId;
    void reapOrphanedRuns(set, routeRun(requestedRunId, key));
    if (agentResolveError) {
      patchSession(set, key, { error: agentResolveError });
    }
    if (options?.computerUse) {
      // Arm the global Esc-to-stop for this run: the escape hatch out of a
      // machine-driving turn. Disarmed when the turn settles (onDone / a
      // failed spawn), so the system-wide hotkey never outlives the run.
      setComputerUseShortcut(true);
    }
    try {
      // Read-only launch observation, after the lifecycle registration so a
      // fast engine's events cannot precede it, and before the send so the
      // hook sees the turn start rather than its result. Same turnId as
      // beforeTurn/afterTurn.
      dispatchTurnStarted({
        runId: hookRunId,
        turnId: hookRunId,
        engine,
        sessionId: tab.sessionId,
        workspace,
        occurredAt: new Date().toISOString(),
      });
      const result = await ipc.sendMessage({
        runId: requestedRunId,
        engine,
        workspacePath: tab.workspacePath,
        sessionId: tab.sessionId,
        prompt,
        promptContributions,
        nativeCompact: options?.nativeCompact === true,
        imagePaths: images.length ? images : null,
        model,
        effort,
        permission,
        providerId: provider,
        computerUse: options?.computerUse === true,
        memoryBot: memoryToolAvailable ? pinnedBot.id : null,
      });
      confirmPromptContributions(promptContributions);
      if (switchEvent) {
        set((s) => ({
          pendingRuntimeSwitch:
            s.pendingRuntimeSwitch === pendingSwitch ? null : s.pendingRuntimeSwitch,
        }));
        dispatchAfterSwitch({ ...switchEvent, occurredAt: new Date().toISOString() });
      }
      // Rekey the pre-registered lifecycle to the real run id (a no-op when an
      // early event already bound it) and adopt the native session id.
      bindRunLifecycle(hookRunId, result.runId, result.sessionId ?? tab.sessionId);
      settleLaunch(result.sessionId ?? tab.sessionId);
      // Older backends choose their own id. Retire the provisional route.
      if (result.runId !== requestedRunId) {
        const ownerKey = runRouting.get(requestedRunId);
        if (ownerKey && get().bySession[ownerKey]?.computerUseRunId === requestedRunId) {
          patchSession(set, ownerKey, { computerUseRunId: result.runId });
        }
        runRouting.delete(requestedRunId);
        untrackRun(requestedRunId);
      }
      // 宿主能力（插件轮次）靠这个钩子在 spawn 成功后拿到轮次身份；
      // 聊天发送不传，行为不变。
      pendingSend.runId = result.runId;
      options?.onStarted?.({ runId: result.runId, sessionId: result.sessionId ?? null });
      // A whole turn can finish while invoke is still pending. Its session
      // event has then moved the state and done has removed the routing entry.
      const terminal = settledRuns.get(result.runId);
      const knownKey = runRouting.get(result.runId) ?? terminal?.evictedKey ?? Object.keys(get().bySession).find(
        (candidate) => get().bySession[candidate]?.settledRunIds?.includes(result.runId),
      );
      const settled = !!terminal || (knownKey && get().bySession[knownKey]?.settledRunIds?.includes(result.runId));
      // A closed first turn can settle and be evicted before invoke returns.
      // Its pending key is reusable. Retarget the old follow-up route, but
      // never move a replacement tab, its draft or its running turn.
      const evictedPending = terminal?.evictedKey === key && !tab.sessionId;
      if (evictedPending && result.sessionId) {
        terminal.evictedKey = sessionKey(engine, result.sessionId, tab.workspacePath);
      }
      if (terminal && pendingSends.get(key) !== pendingSend) return;
      if (evictedPending && get().openTabs.some(t =>
        sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
      ) && !get().bySession[key]?.settledRunIds?.includes(result.runId)) return;
      // A turn that settled while invoke was pending still needs the adoption
      // when its session announcement never arrived (an older backend, or a
      // done that carried the id silently): without it the tab stays pending
      // forever and no one clears its streaming flag. If onSession already
      // migrated the state, bySession[key] is gone and this stays a no-op.
      const stillPending = evictedPending || (get().bySession[key] !== undefined && (!knownKey || knownKey === key));
      // A session event may have adopted this run while a new draft already owns the old key.
      const adopted = result.sessionId && knownKey === sessionKey(engine, result.sessionId, tab.workspacePath);
      if (result.sessionId && !tab.sessionId && !adopted
          && (!settled || (knownKey && get().bySession[knownKey]?.interrupted) || stillPending)) {
        // Preassigned native id (grok): adopt immediately.
        if (!pluginNew) migrateSelectedBot(tab.workspacePath, result.sessionId);
        const newKey = sessionKey(
          engine,
          result.sessionId,
          tab.workspacePath,
        );
        if (!pluginNew) adoptNativeContributions(set, engine, tab.workspacePath, result.sessionId);
        if (model) {
          void ipc
            .rememberSessionModel?.(engine, result.sessionId, model)
            ?.catch(() => {});
        }
        const savedEffort = get().bySession[key]?.nextEffort ?? effort;
        if (savedEffort && stillPending) {
          void ipc
            .rememberSessionEffort?.(engine, result.sessionId, savedEffort)
            ?.catch(() => {});
        }
        if (provider) {
          void ipc
            .rememberSessionProvider?.(engine, result.sessionId, provider)
            ?.catch(() => {});
        }
        if (!settled) void reapOrphanedRuns(set, routeRun(result.runId, newKey));
        // Whether this set is the one that hands the active tab its native
        // id: when the session event beat this response, onSession already
        // adopted it and announced the activation.
        const before = get().active;
        const activeWasPending =
          !pluginNew && before?.engine === engine &&
          before.sessionId === null &&
          before.workspacePath === tab.workspacePath;
        set((s) => {
          const bySession = { ...s.bySession };
          if (bySession[key]) {
            const pending = bySession[key];
            if (!pluginNew && engine === "codex") {
              const draft = s.openTabs.find(t => sameTab(t, engine, null, tab.workspacePath));
              const permission = draft?.permission ?? pending.closedDraft?.permission;
              if (permission) rememberCodexPermission({ ...tab, sessionId: result.sessionId, permission });
            }
            bySession[newKey] = { ...pending, closedDraft: undefined };
            if (newKey !== key) delete bySession[key];
          }
          // Stamp only the tab that owns this run; blanketing every pending
          // tab of this engine+workspace would create duplicate session tabs.
          let stamped = false;
          const openTabs = dedupeTabs(
            s.openTabs.map((t) => {
              if (
                pluginNew || stamped ||
                t.engine !== engine ||
                t.sessionId !== null ||
                t.workspacePath !== tab.workspacePath
              ) {
                return t;
              }
              stamped = true;
              return { ...t, sessionId: result.sessionId, effort: undefined };
            }),
          );
          // Only the active tab adopts the native id on `active`; a
          // background drain leaves the user's current tab untouched.
          const active =
            !pluginNew && s.active &&
            s.active.engine === engine &&
            s.active.sessionId === null &&
            s.active.workspacePath === tab.workspacePath
              ? { ...s.active, sessionId: result.sessionId, effort: undefined }
              : s.active;
          // The draft typed while the CLI was starting follows the tab to the
          // native key: the composer reads the native key afterwards, so a
          // draft left under `new:` would read back as "" and wipe the field.
          const drafts = { ...s.drafts };
          if (newKey !== key && drafts[key] !== undefined) {
            if (drafts[newKey] === undefined) drafts[newKey] = drafts[key];
            delete drafts[key];
          }
          // Un-sent attachments ride along too (see the draft note above):
          // a picture attached before the CLI assigned the session id is
          // still waiting in the composer of THIS conversation — or still
          // being saved, which the recorded move redirects. Only when this
          // set is the migration: if the session event beat this response,
          // onSession already moved them, and recording the move again would
          // pull a picture pasted since into the next new chat (same key)
          // over to this session.
          const attachments =
            evictedPending || s.bySession[key] !== undefined ? moveComposerState(s, key, newKey) : {};
          return {
            bySession,
            openTabs,
            active,
            drafts,
            ...attachments,
            pendingPlanReviewsByKey: movePendingPlanReviews(s.pendingPlanReviewsByKey, key, newKey),
            streamingByKey: moveSessionFlag(s.streamingByKey, key, newKey),
            retryingByKey: moveSessionFlag(s.retryingByKey, key, newKey),
          };
        });
        persistTabs(get().openTabs, get().active);
        // The adopting tab may be the active one: its sessionId just went
        // null → native id, so the retained activation (emitted when the
        // pending tab was focused) is stale and can never be repaired by
        // emitSessionSelectionChanged, which matches on engine+sessionId.
        // Re-emit with the current selection.
        const adoptedActive = get().active;
        if (
          activeWasPending &&
          adoptedActive?.engine === engine &&
          adoptedActive.sessionId === result.sessionId &&
          adoptedActive.workspacePath === tab.workspacePath
        ) {
          emitSessionActivated(
            engine,
            result.sessionId,
            sessionSelection(get(), engine, result.sessionId, tab.workspacePath),
          );
        }
        // Sidebar row + tab title pick the new session up immediately
        // instead of waiting for the post-turn rescan.
        upsertSessionMetaInto(
          set,
          optimisticMeta(
            engine,
            result.sessionId,
            tab.workspacePath,
            firstLineTitle(prompt),
          ),
        );
        const createdTab = { ...tab, sessionId: result.sessionId };
        const createdKey = sessionKey(engine, result.sessionId, tab.workspacePath);
        if (!get().createdSessionKeys[createdKey]) {
          set((s) => ({
            createdSessionKeys: { ...s.createdSessionKeys, [createdKey]: true },
          }));
          dispatchSessionCreated(sessionLifecycleBase(get, createdTab));
        }
      } else if (!runRouting.has(result.runId) && !settled && get().bySession[key]) {
        // The engine can announce its session id while the invoke is in
        // flight; onSession rekeys the run to the native key then, and
        // routing it back to the pre-send key would strand the live turn
        // there while the tab renders the native key. If the pending state
        // is already gone the turn migrated (and possibly settled): routing
        // the id back would resurrect a dead pending key on the next event.
        void reapOrphanedRuns(set, routeRun(result.runId, key));
      }
      replayBufferedEngineEvents(result.runId, replayDeps);
      // Stop can precede native spawn while invoke is still in flight; retry
      // the interrupt now that the backend has registered the child.
      // Session adoption may have moved the state, so read the live key.
      const liveKey = runRouting.get(result.runId) ?? knownKey ?? (
        result.sessionId && !tab.sessionId
          ? sessionKey(engine, result.sessionId, tab.workspacePath)
          : key);
      const live = get().bySession[liveKey];
      if (pendingSend.cancelled || live?.interrupted) {
        // Keep the route until the in-flight Stop confirms this run ended.
        if (interruptingRunTerminals.has(result.runId)) return;
        if (live?.interrupted && live.streaming && runRouting.get(result.runId) === liveKey) {
          try {
            await interruptOwnedRun(result.runId);
          } catch {
            if (runRouting.get(result.runId) === liveKey && get().bySession[liveKey]?.interrupted) {
              patchSession(set, liveKey, { error: i18n.t("chat.queueStopFailed") });
            }
          }
        } else {
          // A replacement may already own the session. Only stop the acknowledged run.
          settleInterruptedRun(liveKey, result.runId);
          await ipc.interruptSession(result.runId).catch(() => false);
        }
      }
    } catch (error) {
      if (pendingSend.cancelled) finishRunLifecycle(hookRunId, "cancelled");
      else finishRunLifecycle(hookRunId, "failed", String(error));
      settleLaunch();
      // An authoritative terminal event already completed this turn. Its
      // late transport error must not fail another turn using the same key.
      if (settledRuns.has(requestedRunId)) return;
      const failedKey = runRouting.get(requestedRunId) ?? key;
      runRouting.delete(requestedRunId);
      const conflict = String(error).includes("CCGUI_FOLLOWUP_CHANGED");
      const uncertain = String(error).includes("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
      const recoveryFailed = (error instanceof Error ? error.message : error) === "CCGUI_CODEX_HISTORY_RECOVERY_FAILED";
      const sendError = uncertain ? i18n.t("chat.followupDeliveryUnknown")
        : conflict ? i18n.t("chat.followupChanged") : recoveryFailed ? errorText(error) : String(error);
      const resumed = routedRunsFor(failedKey).some(id => !priorRoutes.has(id));
      const ownsSend = !pendingSend.cancelled && pendingSends.get(key) === pendingSend;
      if (!uncertain && (!ownsSend || conflict || recoveryFailed || resumed || lifecycle.priorTurnSettled || options?.onStarted)) {
        withdrawUnsent(failedKey);
      }
      untrackRun(requestedRunId);
      dropRunUsage(requestedRunId);
      const failed = get().bySession[failedKey];
      if (pendingSend.cancelled && failed?.interrupted && failed.streaming &&
          !pendingSends.has(failedKey) && !routedRunsFor(failedKey).length) {
        settleInterruptedSession(failedKey);
        if (options?.computerUse) releaseComputerUseIfIdle(get());
      }
      if (ownsSend) {
        if (options?.computerUse) releaseComputerUseIfIdle(get());
        if (!resumed) {
          set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, failedKey, false) }));
          patchSession(set, failedKey, {
            error: sendError, deliveryUncertain: uncertain, streaming: false, turnStartedAt: null,
          });
          // A failed launch has no terminal event to drain its queue.
          void get().refreshSessionUsage(failedKey);
          if (!uncertain && !recoveryFailed && (!conflict || lifecycle.priorTurnSettled) && !get().bySession[failedKey]?.interrupted) {
            drainQueue(failedKey);
          }
        } else if (uncertain || !options?.onStarted) {
          patchSession(set, failedKey, { error: sendError, deliveryUncertain: uncertain });
        }
      }
      if (options?.onStarted) throw error;
    } finally {
      releaseUnacked();
      if (pendingSends.get(key) === pendingSend) pendingSends.delete(key);
      replayUnclaimedEvents(replayDeps);
    }
  }

  /** Flag a finished background session as unseen so the sidebar shows the
   * green dot until the user opens it; the watched active tab never flags. */
  function markUnseenIfBackground(key: string) {
    const active = get().active;
    const activeKey = active
      ? sessionKey(active.engine, active.sessionId, active.workspacePath)
      : null;
    if (key === activeKey) return;
    set((s) => (s.unseen[key] ? {} : { unseen: { ...s.unseen, [key]: true } }));
  }

  /** After a turn ends, send the oldest queued message for that session. */
  function drainQueue(key: string, confirmedItem?: QueuedMessage) {
    const s = get();
    const session = s.bySession[key];
    if (!session || session.streaming || session.interrupted || !session.queue.length || preparing.has(key)) return;
    const [head, ...rest] = session.queue;
    if ((head.manualOnly && head !== confirmedItem) || head.blocked) return;
    const tab = sourceTab(key, head.source);
    if (!tab) {
      patchSession(set, key, { queue: [{ ...head, manualOnly: true }, ...rest], error: i18n.t("chat.queuePaused") });
      return;
    }
    preparing.set(key, head);
    const launch = { item: head, valid: true, source: head.source ?? origin(tab) };
    checkingQueue.set(key, launch);
    void sendPrompt(tab, head.text, head.images, {
      computerUse: head.computerUse,
    }, launch).finally(() => {
      if (checkingQueue.get(key) === launch) checkingQueue.delete(key);
    });
  }

  function settleInterruptedSession(key: string) {
    // Settle locally FIRST: the killed run's done event can arrive while
    // the kill IPCs below are still in flight, and onDone drains the queue
    // whenever interrupted is still false — that would fire the next
    // queued message right after the user pressed stop.
    const pending = drainPending(key);
    set((s) => {
      const cur = s.bySession[key] ?? EMPTY_SESSION;
      const messages = settleLiveRows(applyPendingStream(cur, pending));
      return {
        bySession: {
          ...s.bySession,
          [key]: {
            ...cur,
            messages: cancelPendingQuestions(messages),
            streaming: false,
            interrupted: true,
            compaction: null,
            turnStartedAt: null,
            retry: null,
          },
        },
        streamingByKey: setSessionFlag(s.streamingByKey, key, false),
        retryingByKey: setSessionFlag(s.retryingByKey, key, false),
      };
    });
  }

  function settleInterruptedRun(key: string, runId: string) {
    if (askLoops.get(key)?.runId === runId) askLoops.delete(key);
    finishRunLifecycle(runId, "cancelled");
    const session = get().bySession[key];
    if (session) patchSession(set, key, { settledRunIds: rememberSettledRun(session, runId) });
    runRouting.delete(runId);
    untrackRun(runId);
    dropRunUsage(runId);
  }

  async function interruptOwnedRun(runId: string) {
    const originalKey = runRouting.get(runId);
    if (!originalKey) return;
    if (stoppingRuns.has(runId) || interruptingRunTerminals.has(runId)) throw new Error("run_stop_pending");
    cancelRefreshCheck(originalKey);
    const terminals: ChatEngineEvent[] = [];
    interruptingRunTerminals.set(runId, terminals);
    try {
      // Esc can arrive before spawn, even after an early session adoption.
      // Remember it by launch ID. sendPrompt retries with the acknowledged
      // ID if this first interrupt reaches the host before registration.
      const launching = ownsComputerUse(get().bySession[originalKey], runId)
        ? [...pendingSends.values()].find(send => send.runId === runId)
        : undefined;
      if (launching) {
        launching.cancelled = true;
        void ipc.interruptSession(runId).catch(() => false);
      } else {
        let stopped: boolean;
        try {
          stopped = await ipc.interruptSession(runId);
        } catch (error) {
          if (!terminals.length) throw error;
          stopped = false;
        }
        if (!stopped && !terminals.length) throw new Error("run_stop_failed");
      }
      const key = runRouting.get(runId);
      if (!key) return;
      const pending = pendingSends.get(key);
      const computerUse = ownsComputerUse(get().bySession[key], runId);
      if (pending?.runId === runId) pending.cancelled = true;
      const shared = (pending && pending.runId !== runId)
        || [...runRouting].some(([other, route]) => other !== runId && route === key);
      if (!shared) settleInterruptedSession(key);
      else {
        const messages = get().bySession[key]?.messages;
        if (messages) patchSession(set, key, { messages: cancelPendingQuestions(messages, [runId]) });
      }
      settleInterruptedRun(key, runId);
      if (computerUse) releaseComputerUseIfIdle(get());
      if (!shared) void get().refreshSessionUsage(key);
    } finally {
      interruptingRunTerminals.delete(runId);
      if (terminals.length) {
        handleEngineEvents(terminals, {
          set,
          get,
          drainQueue,
          markUnseenIfBackground,
          upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
          refreshSessionUsage: (key) => get().refreshSessionUsage(key),
        });
      }
    }
  }

  /** 按会话 key 中断：公共 `interrupt(target)` 与队列「立即发送」共用。
   *  key 而不是会话对象，是因为后台会话的排队项只有 key。 */
  async function interruptByKey(key: string, replacing = false) {
    cancelRefreshCheck(key);
    preparing.delete(key);
    checkingQueue.delete(key);
    // An in-flight send is awaiting plugin beforeTurn hooks: mark it cancelled
    // so its late launch does not start a run the user already stopped.
    const pendingSend = pendingSends.get(key);
    if (pendingSend) {
      pendingSend.cancelled = true;
      pendingSends.delete(key);
      if (pendingSend.restoreUnsent) {
        pendingSend.release?.();
        pendingSend.restoreUnsent();
        set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, key, false) }));
        patchSession(set, key, { streaming: false, interrupted: true, compaction: null });
        return true;
      }
    }
    // 停止范围在等待 IPC 前固定，后发轮次不在这次请求内。
    const deadRunIds: string[] = [];
    const terminals = new Map<string, ChatEngineEvent[]>();
    for (const [runId, routed] of runRouting) {
      if (routed !== key || stoppingRuns.has(runId)) continue;
      deadRunIds.push(runId);
      if (!replacing) stoppingRuns.add(runId);
      else if (!interruptingRunTerminals.has(runId)) {
        // An old done may arrive before the stop reply. It confirms that run
        // ended, but must not settle a newer turn sharing the same session.
        const events: ChatEngineEvent[] = [];
        terminals.set(runId, events);
        interruptingRunTerminals.set(runId, events);
      }
    }
    const computerUse = deadRunIds.some(id => ownsComputerUse(get().bySession[key], id));
    if (replacing) patchSession(set, key, { interrupted: true });
    else settleInterruptedSession(key);
    // Registry is keyed by native session id once known; before that the
    // run id routes. Try both.
    const sessionId = key.includes("/") ? key.slice(key.indexOf("/") + 1) : "";
    const bySession = sessionId && !key.startsWith("new:") && (!deadRunIds.length || !key.startsWith("codex/"))
      ? await ipc.interruptSession(sessionId).catch(() => false) : false;
    const results = await Promise.all(
      deadRunIds.map((runId) => ipc.interruptSession(runId).catch(() => false)),
    );
    for (const id of terminals.keys()) interruptingRunTerminals.delete(id);
    const ended = (index: number) => results[index] || terminals.get(deadRunIds[index])?.length ||
      !runRouting.has(deadRunIds[index]) || (bySession && deadRunIds.length === 1);
    const confirmed = deadRunIds.length ? deadRunIds.every((_, index) => ended(index)) : Boolean(bySession || pendingSend);
    // A first turn can acquire a native session id while the stop is in flight.
    // Only settle the runs captured above, even if a newer turn shares their key.
    const completed = new Set<string>();
    deadRunIds.forEach((id, index) => {
      if (!replacing) stoppingRuns.delete(id);
      if (replacing && !ended(index)) return;
      const owner = runRouting.get(id);
      if (owner) {
        completed.add(owner);
        settleInterruptedRun(owner, id);
      }
    });
    if (confirmed && !completed.size) completed.add(key);
    for (const owner of completed) {
      const current = get().bySession[owner];
      if (replacing && current?.interrupted && current.streaming && !routedRunsFor(owner).length) {
        settleInterruptedSession(owner);
      }
      if (current && !get().bySession[owner]?.streaming) void get().refreshSessionUsage(owner);
    }
    if (computerUse) releaseComputerUseIfIdle(get());
    return confirmed;
  }

  async function stopTurn(key: string, confirm: boolean, source?: QueueSource) {
    const since = get().composerAttachmentMoves?.seq ?? 0;
    const request: StopRequest = {
      currentKey: () => resolveAttachmentKey(get().composerAttachmentMoves, key, since),
      source, valid: true,
    };
    stops.add(request);
    try {
      const stopped = await interruptByKey(key, confirm);
      const owner = request.currentKey();
      if (!owner) return null;
      const current = get().bySession[owner];
      if (confirm && !stopped && current?.interrupted && current.streaming) {
        patchSession(set, owner, { error: i18n.t("chat.queueStopFailed") });
      }
      return stopped && request.valid ? owner : null;
    } finally {
      stops.delete(request);
    }
  }

  return {
    drainQueue,
    markUnseenIfBackground,
    cancelPreparing(matches) {
      for (const launch of launches) {
        if (!matches(launch.target)) continue;
        launch.discarded = true;
        const key = keyOfTarget(launch.target, null);
        checkingQueue.delete(key);
        preparing.delete(key);
        launch.cancel?.();
        launches.delete(launch);
      }
    },
    onPermissionTransition(tab, permission) {
      const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
      if (permission !== "bypass" && tab.permission === "bypass") {
        for (const launch of launches) {
          if (sameTab(launch.target, tab.engine, tab.sessionId, tab.workspacePath)) launch.revoked = true;
        }
      }
      pauseQueue(key, source => source.workspacePath === tab.workspacePath && source.permission !== permission);
    },
    onQueueSelection(state, previous) {
      if (state.permission === previous.permission && state.openTabs === previous.openTabs &&
          state.engines === previous.engines) return;
      // Changing back must not re-authorize a waiting or edited message.
      const keys = new Set(checkingQueue.keys());
      for (const stop of stops) {
        const key = stop.currentKey();
        if (key && stop.source) keys.add(key);
      }
      for (const tab of state.openTabs) {
        const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
        if (state.bySession[key]?.queue.length) keys.add(key);
      }
      for (const key of keys) pauseQueue(key, source => !sourceTab(key, source));
    },

    send: async (prompt, images, options, target) => {
      const session = target === undefined ? get().active : target;
      if (!session) return;
      const key = keyOfTarget(session, null);
      const current = get().bySession[key];
      if (current?.queue.length && !current.queue[0].manualOnly && !current.streaming && !current.interrupted &&
          !options?.onStarted && !options?.nativeCompact) {
        get().queueMessage(prompt, images, options, session);
        drainQueue(key);
        return;
      }
      await sendPrompt(session, prompt, images, options);
    },

    respondToGrant: async (key, seq, accept) => {
      const message = get().bySession[key]?.messages.find((m) => m.grant && (m.actionSeq ?? m.seq) === seq);
      if (!message || message.role !== "grant" || message.grant?.status !== "pending") {
        return;
      }
      if (!accept) {
        patchGrantBySeq(set, key, seq, () => ({ status: "declined" }));
        return;
      }
      const path = message.path;
      if (!path) return;
      try {
        await ipc.grantRoot(path);
        patchGrantBySeq(set, key, seq, (grant) => ({
          ...grant,
          status: "granted",
        }));
      } catch (error) {
        patchSession(set, key, { error: errorText(error) });
      }
    },

    respondToPlanReview: async (key, planId, expectedRevision, decision, feedback) => {
      const row = (get().bySession[key]?.messages ?? []).find(
        (m) =>
          m.planReview?.planId === planId &&
          m.planReview?.revision === expectedRevision,
      );
      const record = row?.planReview;
      // Only an open revision can be decided; anything else (already
      // submitted, settled, unknown) is a stale click the backend CAS would
      // reject anyway.
      if (
        !record ||
        (record.status !== "awaiting_review" && record.status !== "deferred")
      ) {
        return { kind: "error", error: i18n.t("chat.planReviewNotPending") };
      }
      const text = feedback?.trim() || undefined;
      if (decision === "request_changes" && !text) {
        return { kind: "error", error: i18n.t("chat.planReviewFeedbackRequired") };
      }
      if (decision !== "defer" && !record.complete) {
        return { kind: "error", error: i18n.t("chat.planReviewIncomplete") };
      }
      const revertTo = record.status;
      patchPlanReview(set, key, planId, expectedRevision, (cur) => ({
        ...cur,
        status: "submitting",
      }));
      try {
        const outcome = await ipc.respondPlanReview(
          planId,
          expectedRevision,
          decision,
          text,
        );
        // Applied or conflict, the returned record is the backend's truth:
        // a conflict replaces the card with the current state instead of
        // pretending the submit landed.
        patchPlanReview(set, key, planId, expectedRevision, () => outcome.review, true);
        return outcome.outcome === "applied"
          ? { kind: "applied", record: outcome.review }
          : { kind: "conflict", record: outcome.review };
      } catch (error) {
        // Never fake success: the card returns to its pre-submit status so
        // the user can retry (or the next settled event resolves it).
        patchPlanReview(set, key, planId, expectedRevision, (cur) =>
          cur.status === "submitting" ? { ...cur, status: revertTo } : cur,
        );
        return { kind: "error", error: errorText(error) };
      }
    },

    resumePlanReview: (key, resume) => {
      set((s) => {
        const cur = s.bySession[key];
        if (!cur || cur.planReviewResume === resume) return {};
        return {
          bySession: { ...s.bySession, [key]: { ...cur, planReviewResume: resume } },
          pendingPlanReviewsByKey: updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, planReviewsIn(cur.messages), resume),
        };
      });
    },

    respondToToolPermission: async (key, runId, requestId, allow) => {
      const pending = () => get().bySession[key]?.messages.some(({ question }) =>
        question?.permission && question.runId === runId &&
        question.requestId === requestId && question.status === "pending",
      );
      if (!pending()) return;
      // Only the host's settlement confirms a decision, including replies
      // from another window and timeouts while this client was submitting.
      try {
        await ipc.answerQuestion(runId, requestId, allow === true ? { decision: "allow" } : null);
      } catch (error) {
        if (pending()) patchSession(set, key, { error: errorText(error) });
      }
    },

    respondToQuestion: async (key, seq, answers) => {
      const message = get().bySession[key]?.messages.find((m) => m.question && (m.actionSeq ?? m.seq) === seq);
      const question = message?.question;
      if (
        !message ||
        message.role !== "question" ||
        !question ||
        question.permission ||
        question.status !== "pending"
      ) {
        return;
      }
      // A multi-select round is answered through the CLI's free-form row, whose
      // editor then carries the picked labels: replying to the select frame with
      // a label only toggles the CLI's own set and re-asks the same question.
      const loop = answers
        ? beginAskSubmit(key, seq, answerText(answers))
        : undefined;
      try {
        await ipc.answerQuestion(
          question.runId,
          question.requestId,
          loop ? { [loop.base]: ASK_OTHER_OPTION } : answers,
        );
        patchQuestionByRequestId(set, key, question.runId, question.requestId, (cur) => ({
          ...cur,
          status: answers ? ("answered" as const) : ("dismissed" as const),
          ...(answers ? { answers } : {}),
        }));
        // Skipping abandons the round: the CLI settles it as cancelled.
        if (!answers) askLoops.delete(key);
      } catch (error) {
        // The answer never reached the process (the run is gone): surface it;
        // a later question_settled event resolves the still-pending card.
        if (loop) revertAskSubmit(key, seq);
        patchSession(set, key, { error: errorText(error) });
      }
    },

    resendLastUser: async (key) => {
      const s = get();
      if (s.streamingByKey[key]) return; // a turn is already running
      const messages = s.bySession[key]?.messages ?? [];
      const lastUser = [...messages].reverse().find((m) => m.role === "user");
      if (!lastUser) return;
      const source = origins.get(lastUser);
      const tab = sourceTab(key, source) ?? (!source && s.active && keyOfTarget(null, s.active) === key &&
        !s.openTabs.length ? s.active : undefined);
      if (!tab) {
        patchSession(set, key, { error: i18n.t("chat.queuePaused") });
        return;
      }
      await sendPrompt(tab, lastUser.text, lastUser.images ?? [], {
          computerUse: computerUseRows.has(lastUser),
        });
    },

    queueMessage: (text, images, options, target) => {
      const session = target === undefined ? get().active : target;
      if (!session || (!text.trim() && images.length === 0)) return;
      const key = sessionKey(
        session.engine,
        session.sessionId,
        session.workspacePath,
      );
      set((s) => {
        const prev = s.bySession[key] ?? EMPTY_SESSION;
        return {
          bySession: {
            ...s.bySession,
            [key]: {
              ...prev,
              queue: [
                ...prev.queue,
                {
                  id: newId(),
                  text,
                  images,
                  source: origin(s.openTabs.find(candidate =>
                    sameTab(candidate, session.engine, session.sessionId, session.workspacePath)) ?? session),
                  queuedAt: Date.now(),
                  computerUse: options?.computerUse === true,
                },
              ],
            },
          },
        };
      });
    },

    removeQueued: (id, key) => {
      const target = resolveKey(key, get().active);
      const session = get().bySession[target];
      if (!session) return;
      const head = session.queue[0];
      patchSession(set, target, {
        queue: session.queue.filter(item => item.id !== id),
        ...(head?.id === id && head.blocked ? { error: null } : {}),
      });
      if (head?.id === id && (head.blocked || head.manualOnly) && !session.interrupted) drainQueue(target);
    },
    /** Reorder one queued message a single step. The card paints newest
     *  first, so "up" walks the row toward the end of the send order (sent
     *  later) and "down" toward the head (sent sooner); a move past either
     *  end is a no-op. */
    moveQueued: (id, direction, key) => {
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return;
      set((s) => {
        const prev = s.bySession[targetKey];
        if (!prev) return {};
        const index = prev.queue.findIndex((item) => item.id === id);
        if (index < 0) return {};
        const target = direction === "up" ? index + 1 : index - 1;
        if (target < 0 || target >= prev.queue.length) return {};
        const queue = [...prev.queue];
        [queue[index], queue[target]] = [queue[target], queue[index]];
        return {
          bySession: {
            ...s.bySession,
            [targetKey]: { ...prev, queue },
          },
        };
      });
    },
    clearQueue: (key) => {
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return;
      set((s) => {
        const prev = s.bySession[targetKey];
        if (!prev || prev.queue.length === 0) return {};
        return {
          bySession: {
            ...s.bySession,
            [targetKey]: { ...prev, queue: [] },
          },
        };
      });
    },

    /** Jump the queue with one message. An engine takes one prompt at a time,
     *  so "now" means stopping the turn in flight; the row moves to the head
     *  and the stop's own park is lifted, so the exit drain sends this message
     *  instead of waiting the turn out. The rows behind it follow on the next
     *  settle. */
    sendQueuedNow: async (id, key) => {
      let targetKey = resolveKey(key, get().active);
      if (!targetKey || pendingStop(targetKey)) return;
      const session = get().bySession[targetKey];
      const selected = session?.queue.find(entry => entry.id === id);
      if (!selected || !session) return;
      const tab = sourceTab(targetKey, selected.source);
      if (!tab) {
        patchSession(set, targetKey, { error: i18n.t("chat.queuePaused") });
        return;
      }
      preparing.delete(targetKey);
      if (session.streaming) {
        const owner = await stopTurn(targetKey, true, selected.source ?? origin(tab));
        if (!owner) return;
        targetKey = owner;
      }
      const current = get().bySession[targetKey];
      if (!current || !sourceTab(targetKey, selected.source)) return;
      if (current.streaming || current.queue.find(entry => entry.id === id) !== selected) return;
      // Local validation may have restored a cancelled prompt ahead of the original queue.
      const offset = current.queue.indexOf(session.queue[0]);
      if (offset < 0 || current.queue.slice(0, offset).some(item => !item.manualOnly) ||
          session.queue.some((item, index) => current.queue[index + offset] !== item)) return;
      const { blocked, ...item } = selected;
      set((s) => {
        const prev = s.bySession[targetKey] ?? EMPTY_SESSION;
        return {
          bySession: {
            ...s.bySession,
            [targetKey]: {
              ...prev,
              queue: [item, ...prev.queue.filter((entry) => entry.id !== id)],
              interrupted: false,
            },
          },
        };
      });
      drainQueue(targetKey, item);
    },

    interrupt: async (target, runId) => {
      if (runId !== undefined) return interruptOwnedRun(runId);
      const key = keyOfTarget(target === undefined ? get().active : target, null);
      if (!key) return;
      const pending = pendingStop(key);
      if (pending) {
        // A second Stop cancels the replacement requested by Send Now.
        pending.valid = false;
        return;
      }
      const session = get().bySession[key];
      const confirm = !!session?.streaming && (routedRunsFor(key).length > 0 || !pendingSends.has(key));
      await stopTurn(key, confirm);
    },

    compactContext: async (key?: string, options?: { trigger?: "manual" | "threshold" }) => {
      const { active, streamingByKey, openTabs } = get();
      const targetKey =
        key ??
        (active
          ? sessionKey(active.engine, active.sessionId, active.workspacePath)
          : "");
      if (!targetKey) return;
      if (streamingByKey[targetKey]) return;
      const targetTab = active && keyOfTarget(null, active) === targetKey ? active :
        openTabs.find(
          (t) =>
            sessionKey(t.engine, t.sessionId, t.workspacePath) === targetKey,
        );
      if (!targetTab) return;

      // The tail status strip swaps its label for the whole run. `automatic`
      // stays false: this is a /compact turn we own, so the settle path below
      // (and the done/end handlers) clear it. The engine's own mid-turn
      // compaction events are the only producer of automatic: true, and they
      // must not take ownership of this flag. `trigger` records who asked.
      patchSession(set, targetKey, {
        compaction: {
          automatic: false,
          startedAt: Date.now(),
          trigger: options?.trigger ?? "manual",
        },
      });

      // Track the compaction turn completion so callers (and UI) can await it.
      let cleanup: (() => void) | undefined;
      const completionPromise = new Promise<void>((resolve) => {
        let started = false;
        let timeoutId: ReturnType<typeof setTimeout> | null = null;
        const unsub = subscribe(() => {
          const currentStreaming = get().streamingByKey;
          const isStreaming = Boolean(
            currentStreaming[targetKey] ||
              (targetTab.sessionId &&
                currentStreaming[
                  sessionKey(
                    targetTab.engine,
                    targetTab.sessionId,
                    targetTab.workspacePath,
                  )
                ]),
          );
          if (isStreaming) {
            started = true;
          } else if (started) {
            done();
          }
        });

        const done = () => {
          if (timeoutId) clearTimeout(timeoutId);
          unsub();
          resolve();
        };

        timeoutId = setTimeout(done, 120_000);
        cleanup = () => {
          if (timeoutId) clearTimeout(timeoutId);
          unsub();
        };
      });

      try {
        await sendPrompt(targetTab, "/compact", [], { nativeCompact: true });
      } catch (error) {
        cleanup?.();
        patchSession(set, targetKey, { compaction: null, error: errorText(error) });
        throw error;
      }

      await completionPromise;
      // After compaction turn finishes, wait briefly for engine to persist session file,
      // then refresh session usage snapshot.
      await new Promise((r) => setTimeout(r, 400));
      const latestTab =
        get().openTabs.find(
          (t) =>
            sessionKey(t.engine, t.sessionId, t.workspacePath) === targetKey,
        ) ?? get().active;
      const finalKey = latestTab
        ? sessionKey(
            latestTab.engine,
            latestTab.sessionId,
            latestTab.workspacePath,
          )
        : targetKey;
      await get().refreshSessionUsage(finalKey);
      // The settle paths clear the flag as well; this covers the subscription
      // timing out while the run keeps streaming in the background — the
      // indicator then belongs to that turn, not to compaction.
      if (get().bySession[targetKey]?.compaction?.automatic === false) {
        patchSession(set, targetKey, { compaction: null });
      }
    },

    refreshSessionUsage: async (key?: string) => {
      const { active, openTabs } = get();
      const targetKey =
        key ??
        (active
          ? sessionKey(active.engine, active.sessionId, active.workspacePath)
          : "");
      if (!targetKey) return;
      // A background/closed tab must never fall back to the active session.
      const targetTab = openTabs.find(
        (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === targetKey,
      );
      const slashIdx = targetKey.indexOf("/");
      const engine = targetTab?.engine ?? targetKey.slice(0, slashIdx);
      const sessionId = targetTab?.sessionId ?? targetKey.slice(slashIdx + 1);
      if (targetKey.startsWith("new:") || slashIdx < 1 || !engine || !sessionId) return;
      const before = get().bySession[targetKey];
      if (!before) return;
      const beforeTotal = parseUsage(before.usage)?.total ?? null;

      try {
        // The engine flushes a turn's final usage into the transcript file a
        // moment after the settle event fires, so a read that still shows the
        // pre-turn snapshot is retried briefly instead of leaving the meter
        // stale. A read that resolves *behind* a newer live report is dropped
        // outright — live data wins and the file catches up on a later
        // refresh; patching it back would resurrect the stale totals and drop
        // the live context window.
        //
        // "Newer" is decided by object identity, not by comparing totals: a
        // claude result line carries the turn's *summed* billing (every
        // request of the turn added up), so the settled value is always
        // larger than the file's occupancy snapshot. A magnitude test would
        // therefore read every claude re-read as stale and leave the meter
        // parked on the sum, far past the window it is measured against.
        for (let attempt = 0; attempt < 3; attempt += 1) {
          const page = await loadHistoryPage(
            engine,
            sessionId,
            targetTab?.workspacePath ?? "",
            100,
          );
          const latestUsage =
            [...page.messages].reverse().find((m) => m.usage)?.usage ?? page.latestUsage ?? null;
          if (!latestUsage) return;
          const current = get().bySession[targetKey]?.usage;
          // A report that landed while this read was in flight replaced the
          // usage object; anything else left it untouched (patches spread the
          // session and pass `usage` through by reference).
          if (current !== before.usage) return;
          const latestTotal = parseUsage(latestUsage)?.total ?? null;
          if (beforeTotal !== null && latestTotal === beforeTotal && attempt < 2) {
            const wait = Promise.withResolvers<void>();
            setTimeout(wait.resolve, 300);
            await wait.promise;
            continue;
          }
          // The transcript carries the API's per-message usage and no window;
          // only the live result line reports one. Keep the window already
          // known for this session so the gauge holds its scale.
          patchSession(set, targetKey, {
            usage: mergeUsage(latestUsage, current),
          });
          return;
        }
      } catch (error) {
        console.error("Failed to refresh session usage:", error);
      }
    },
  };
}

import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { newId } from "@/lib/id";
import i18n from "@/lib/i18n";
import {
  dedupeTabs,
  persistTabs,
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
import { dropComposerState, EMPTY_ATTACHMENTS, mergeAttachments, moveComposerState } from "./attachments";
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
import { effectivePermission } from "./permissions";
import {
  buildBotBlock,
  hasAgentBlock,
} from "../components/agent-block";
import {
  clearSelectedBot,
  freezeSelectedBotBlock,
  getSelectedBot,
  migrateSelectedBot,
  watchSelectedBot,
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
import { normalizeWindowsFileMentions } from "@/components/application/ai-chat/file-tags";
import { watchDraft, watchTab } from "./ownership";
import { sendSizeError, REWIND_ATTACHMENTS_ID, REWIND_CONTEXT_ID } from "./rewind-context";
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
  | "editQueued"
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
  /** Flag a finished background session for the sidebar's unseen dot. */
  markUnseenIfBackground: (key: string) => void;
  /** Invalidate any in-flight queue head preparation for a closed tab. */
  invalidateQueuePreparation: (key: string) => void;
} {
  const { set, get, loadHistoryPage, subscribe } = deps;
  // 授权只属于本地这条用户消息，历史记录和别的客户端不能赋予重发权限。
  const computerUseRows = new WeakSet<object>();
  const replayDeps: EngineEventDeps = {
    set, get, drainQueue, markUnseenIfBackground,
    upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
    refreshSessionUsage: (sessionKey) => get().refreshSessionUsage(sessionKey),
  };
  // A replacement can reset the shared interrupted flag. Track cancellation per send.
  const pendingSends = new Map<string, { cancelled: boolean; runId: string }>();
  const preparingDrafts = new Map<string, () => boolean>();

  /**
   * Send a prompt to a specific tab. Unlike the public `send` action this is
   * not bound to the active session, so the queue can drain on a background
   * tab after its turn finishes there.
   */
  async function sendPrompt(
    tab: ActiveSession,
    prompt: string,
    images: string[],
    options?: SendOptions,
    queued?: QueuedMessage,
  ): Promise<boolean> {
    if (!prompt.trim() && images.length === 0) return false;
    const composerText = prompt;
    prompt = normalizeWindowsFileMentions(prompt);
    // A pinned bot's assembled prompt rides along as a tail block the
    // transcript keeps (the bubble strips it back out for display). Slash
    // prompts ("/compact") never get it, and a re-sent committed message
    // already carries its block, so re-injecting would duplicate it.
    //
    // The block is frozen on first send: the rest of this session reuses that
    // exact text, so editing the bot mid-conversation cannot change a prompt
    // the model has already been primed with (and the prefix cache holds).
    const selectedBot = options?.includeSelectedBot === false
      ? null
      : getSelectedBot(tab.workspacePath, tab.sessionId, tab.engine);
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
    let presetBlock: string | undefined;
    if (selectedBot && !prompt.startsWith("/") && !hasAgentBlock(prompt)) {
      // Queue and plugin tasks own their inputs. A direct send belongs to
      // the tab and draft that started resolving this preset.
      const direct = !queued && !options?.onStarted;
      const slot = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
      // Block duplicate clicks only while the *same* draft is resolving.
      // A reopened tab can submit before the previous IPC has returned.
      if (direct && preparingDrafts.get(slot)?.()) return false;
      const owner = direct ? watchTab(slot) : undefined;
      const draft = direct ? watchDraft(slot) : undefined;
      const selection = watchSelectedBot(tab.workspacePath, tab.sessionId, tab.engine);
      const current = () => selection.isCurrent() && (!owner || owner.isCurrent()) && (!draft || draft.isCurrent());
      if (direct) preparingDrafts.set(slot, current);
      try {
        if (selectedBot.block) {
          presetBlock = selectedBot.block;
        } else if (selectedBot.source === "builtIn") {
          // A disabled catalog entry keeps the existing bare-send fallback.
          let resolved;
          try {
            resolved = await ipc.resolveEnabledBuiltInAgent(selectedBot.id);
          } catch {
            agentResolveError = i18n.t("chat.agentUnavailable");
          }
          if (resolved) {
            presetBlock = buildBotBlock({
              name: resolved.name,
              icon: resolved.icon ?? undefined,
              body: assembleBotPrompt({
                bot: builtInBotShell(resolved.name, resolved.prompt),
              }).text,
            });
          }
        } else if (pinnedBot) {
          presetBlock = await buildBotPromptBlock(pinnedBot, { memoryToolAvailable });
        } else {
          agentResolveError = i18n.t("chat.botUnavailable");
        }
        if (!current()) return false;
      } finally {
        if (preparingDrafts.get(slot) === current) preparingDrafts.delete(slot);
        selection.release();
        draft?.release();
        owner?.release();
      }
      if (presetBlock) prompt += `\n\n${presetBlock}`;
    }
    if (options?.isCurrent && !options.isCurrent()) return false;
    const engine = tab.engine;
    // A plugin's fresh run must never share the composer's pending state,
    // even while the backend has not assigned its native id.
    const independent = tab.sessionId === null && options?.allowRewindContext === false;
    const isolatedId = independent ? newId() : null;
    const key = isolatedId ? `run:${isolatedId}` : sessionKey(engine, tab.sessionId, tab.workspacePath);
    const session = get().bySession[key];
    if (get().forkingByKey[key]) return false;
    const useRewind = options?.allowRewindContext !== false;
    const continuation = useRewind && tab.sessionId === null ? session?.continuation : undefined;
    const rewindAttachments = useRewind && Boolean(session?.rewindAttachments);
    const sizeError = sendSizeError(prompt, images, rewindAttachments, !!presetBlock);
    if (sizeError) {
      const error = i18n.t(sizeError);
      patchSession(set, key, { error });
      if (options?.onStarted) throw new Error(error);
      return false;
    }
    if (options?.onStarted && tab.sessionId && (get().streamingByKey[key] || get().bySession[key]?.loading)) {
      throw new Error("session_busy: the session is already running or loading");
    }
    // Computer use asks for the driver; a web-access client or an engine
    // without an MCP-mount path would run the prompt text-only while the user
    // believes the machine is under agent control. Refuse loudly instead of
    // downgrading silently.
    const cuaRefusal = options?.computerUse
      ? computerUseRefusalKey(get().engines, engine)
      : null;
    if (cuaRefusal) {
      patchSession(set, key, { error: i18n.t(cuaRefusal) });
      return false;
    }
    // Commit the prepared selection only after ownership and size checks.
    // Clearing an unavailable selection invalidates its lease by design.
    if (agentResolveError) clearSelectedBot(tab.workspacePath, tab.sessionId, tab.engine);
    else if (presetBlock && !selectedBot?.block) {
      freezeSelectedBotBlock(tab.workspacePath, tab.sessionId, presetBlock, tab.engine);
    }
    options?.onAccepted?.();
    // Resolve BEFORE the optimistic rows land: the patch below writes
    // requestedModel, and a resolver reading it afterwards would see its own
    // write instead of the session's own record.
    // The session's own model, not the engine default: continuing a
    // conversation keeps running the model that conversation uses. Only the
    // request side is read here — what the engine reported running is response
    // evidence and must never become the next `--model` (#1554).
    const model =
      resolveLaunchModel(tab, get().bySession[key], get().models[engine]) ||
      null;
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
    const effort =
      resolveSessionEffort(tab, get().bySession[key], get().efforts[engine]) ??
      null;
    // Remember the level the way the model is remembered: the picker follows
    // the session, so a reopened session — here, in another window, or on the
    // phone — keeps running the level it ran instead of the engine default.
    if (effort) {
      if (tab.sessionId) {
        void ipc
          .rememberSessionEffort?.(engine, tab.sessionId, effort)
          ?.catch(() => {});
      } else {
        rememberEffortForRun(key, effort);
      }
    }
    const provider =
      resolveSessionProvider(
        tab,
        get().bySession[key],
        get().providers[engine],
      ) ?? null;
    if (provider) {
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
    const hookRunId = newId();
    const priorRoutes = new Set(routedRunsFor(key));
    // 队列可能在上次 IPC 回执之前启动。替换当前指针不等于用户按下停止。
    const pendingSend = { cancelled: false, runId: hookRunId };
    pendingSends.set(key, pendingSend);
    // Until the host acknowledges the send, it does not know this run, and a
    // refresh must not read an empty liveRuns answer as "the turn is gone".
    const releaseUnacked = trackUnackedSend(key, hookRunId);
    // Optimistic user message, right away: the hooks below can take up to
    // their timeout, and the turn must be visible (and stoppable) meanwhile.
    set((s) => ({
      streamingByKey: setSessionFlag(s.streamingByKey, key, true),
    }));
    appendCommittedRows(
      set,
      key,
      [
        {
          role: "user",
          text: prompt,
          ts: new Date().toISOString(),
          liveTurnId: hookRunId,
          images: images.length ? [...images] : undefined,
        },
      ],
      {
        streaming: true,
        observedTurn: undefined,
        error: null,
        deliveryUncertain: false,
        interrupted: false,
        turnStartedAt: Date.now(),
        activeModel: model,
        // The launch record: this is what the next send starts from.
        requestedModel: model,
        activeEffort: effort,
        activeProvider: provider,
        // Only the current local launch owns the stop shortcut.
        activeComputerUse: options?.computerUse === true,
        computerUseRunId: options?.computerUse ? hookRunId : undefined,
        // The tail indicator counts this reply, not the one before it.
        turnUsage: null,
        // The check belongs to this run: the launch event reopens it.
        responseCheck: null,
        adjustedImages: undefined,
      },
    );
    const optimisticRow = get().bySession[key]?.messages.at(-1);
    if (optimisticRow && options?.computerUse) computerUseRows.add(optimisticRow);
    // Only the original row belongs to this request. An automatic reply or a
    // newly drained queue item may already follow it when the rejection lands.
    function withdrawUnsent(target: string, restoreQueue?: QueuedMessage) {
      if (pendingSend.cancelled || !optimisticRow) return;
      const state = get();
      const session = state.bySession[target];
      if (!session?.messages.includes(optimisticRow)) return;
      patchSession(set, target, {
        messages: session.messages.filter(row => row !== optimisticRow),
        ...(restoreQueue && { queue: [restoreQueue, ...session.queue] }),
        ...(session.messages.findLast(row => row.role === "user") === optimisticRow && {
          activeComputerUse: false, computerUseRunId: undefined,
        }),
      });
      if (restoreQueue || options?.onStarted) return; // Neither source belongs to the composer.
      state.setDraft(target, [composerText, state.drafts[target]].filter(Boolean).join("\n"));
      if (images.length) {
        state.setComposerAttachments(target, mergeAttachments(
          { ...EMPTY_ATTACHMENTS, images }, state.composerAttachments[target] ?? EMPTY_ATTACHMENTS,
        ));
      }
    }

    function abandonedDuringPreparation() {
      if (!pendingSend.cancelled && pendingSends.get(key) === pendingSend) return false;
      releaseUnacked();
      withdrawUnsent(key);
      if (options?.onStarted) throw new Error("CCGUI_FOLLOWUP_CHANGED");
      return true;
    }
    // A pending switch prepares its handoff in beforeSwitch, which must run
    // before the turn's contributions are collected so the first target turn
    // carries the handoff (and not the second one).
    const pendingSwitch = independent ? null : get().pendingRuntimeSwitch;
    let switchEvent: RuntimeSwitchEvent | null = null;
    if (
      pendingSwitch &&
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
      if (abandonedDuringPreparation()) return false;
    }
    const scope = sessionContributionScope(engine, isolatedId ?? tab.sessionId, tab.workspacePath);
    const beforeTurn = await collectBeforeTurnContributions({
      runId: hookRunId,
      turnId: hookRunId,
      engine,
      sessionId: tab.sessionId,
      workspace,
      occurredAt: new Date().toISOString(),
    });
    if (abandonedDuringPreparation()) return false;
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
      independent,
      contributionScope: independent ? scope : undefined,
      routeKey: key,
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
        promptContributions: rewindAttachments
          ? [...promptContributions, {
            id: continuation ? REWIND_CONTEXT_ID : REWIND_ATTACHMENTS_ID,
            content: continuation ?? "",
            placement: "request-tail",
            visibility: "internal",
            persistence: "turn",
          }]
          : promptContributions,
        nativeCompact: options?.nativeCompact === true,
        imagePaths: images.length ? images : null,
        model,
        effort,
        permission: effectivePermission(
          get().engines,
          engine,
          get().permission,
        ),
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
      if (terminal && pendingSends.get(key) !== pendingSend) return false;
      if (evictedPending && get().openTabs.some(t =>
        sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
      ) && !get().bySession[key]?.settledRunIds?.includes(result.runId)) return false;
      // A turn that settled while invoke was pending still needs the adoption
      // when its session announcement never arrived (an older backend, or a
      // done that carried the id silently): without it the tab stays pending
      // forever and no one clears its streaming flag. If onSession already
      // migrated the state, bySession[key] is gone and this stays a no-op.
      const stillPending = evictedPending || (get().bySession[key] !== undefined && (!knownKey || knownKey === key));
      if (result.sessionId && !tab.sessionId
          && (!settled || (knownKey && get().bySession[knownKey]?.interrupted) || stillPending)) {
        // Preassigned native id (grok): adopt immediately.
        if (!independent) migrateSelectedBot(tab.workspacePath, result.sessionId, tab.engine);
        const newKey = sessionKey(
          engine,
          result.sessionId,
          tab.workspacePath,
        );
        adoptNativeContributions(set, engine, tab.workspacePath, result.sessionId, independent ? scope : undefined);
        if (model) {
          void ipc
            .rememberSessionModel?.(engine, result.sessionId, model)
            ?.catch(() => {});
        }
        if (effort) {
          void ipc
            .rememberSessionEffort?.(engine, result.sessionId, effort)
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
          !independent && before?.engine === engine &&
          before.sessionId === null &&
          before.workspacePath === tab.workspacePath;
        set((s) => {
          const bySession = { ...s.bySession };
          if (bySession[key]) {
            bySession[newKey] = { ...bySession[key], continuation: undefined };
            if (newKey !== key) delete bySession[key];
          }
          // Stamp only the tab that owns this run; blanketing every pending
          // tab of this engine+workspace would create duplicate session tabs.
          let stamped = false;
          const openTabs = dedupeTabs(
            s.openTabs.map((t) => {
              if (
                independent || stamped ||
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
            !independent && s.active &&
            s.active.engine === engine &&
            s.active.sessionId === null &&
            s.active.workspacePath === tab.workspacePath
              ? { ...s.active, sessionId: result.sessionId, effort: undefined }
              : s.active;
          // The draft typed while the CLI was starting follows the tab to the
          // native key: the composer reads the native key afterwards, so a
          // draft left under `new:` would read back as "" and wipe the field.
          const drafts = { ...s.drafts };
          if (!independent && newKey !== key && drafts[key] !== undefined) {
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
            !independent && (evictedPending || s.bySession[key] !== undefined) ? moveComposerState(s, key, newKey) : {};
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
      const sentKey = liveKey;
      if (get().bySession[sentKey] && (rewindAttachments || result.adjustedImages)) {
        patchSession(set, sentKey, {
          rewindAttachments: continuation && sentKey === key && tab.sessionId === null ? true : undefined,
          adjustedImages: result.adjustedImages,
          ...(result.sessionId ? { continuation: undefined } : {}),
        });
      }
      if (pendingSend.cancelled || get().bySession[liveKey]?.interrupted) {
        finishRunLifecycle(result.runId, "cancelled");
        patchSession(set, liveKey, { settledRunIds: rememberSettledRun(get().bySession[liveKey], result.runId) });
        runRouting.delete(result.runId);
        untrackRun(result.runId);
        dropRunUsage(result.runId);
        // A replacement may already own the same native session. Only the
        // immutable run id belongs to this late acknowledgement.
        await ipc.interruptSession(result.runId).catch(() => false);
        return false;
      }
      return pendingSends.get(key) === pendingSend;
    } catch (error) {
      if (pendingSend.cancelled) finishRunLifecycle(hookRunId, "cancelled");
      else finishRunLifecycle(hookRunId, "failed", String(error));
      settleLaunch();
      // An authoritative terminal event already completed this turn. Its
      // late transport error must not fail another turn using the same key.
      if (settledRuns.has(requestedRunId)) return false;
      const failedKey = runRouting.get(requestedRunId) ?? key;
      runRouting.delete(requestedRunId);
      const conflict = String(error).includes("CCGUI_FOLLOWUP_CHANGED");
      const uncertain = String(error).includes("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
      const recoveryFailed = (error instanceof Error ? error.message : error) === "CCGUI_CODEX_HISTORY_RECOVERY_FAILED";
      const detail = errorText(error);
      const rejectedSize = detail === "send_images_too_large" || detail === "send_prompt_too_large";
      const sendError = uncertain ? i18n.t("chat.followupDeliveryUnknown")
        : conflict ? i18n.t("chat.followupChanged")
        : detail === "send_images_too_large" ? i18n.t("chat.sendImagesTooLarge")
        : detail === "send_prompt_too_large" ? i18n.t("chat.promptTooLarge")
        : recoveryFailed ? detail : String(error);
      const resumed = routedRunsFor(failedKey).some(id => !priorRoutes.has(id));
      const ownsSend = !pendingSend.cancelled && pendingSends.get(key) === pendingSend;
      if (!uncertain && (rejectedSize || !ownsSend || conflict || recoveryFailed || resumed || lifecycle.priorTurnSettled || options?.onStarted)) {
        // Image byte limits can only be checked by the host. Return the
        // rejected item to its source without sending it again on this error.
        withdrawUnsent(failedKey, rejectedSize ? queued : undefined);
      }
      untrackRun(requestedRunId);
      dropRunUsage(requestedRunId);
      if (ownsSend) {
        if (options?.computerUse) releaseComputerUseIfIdle(get());
        if (!resumed) {
          set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, failedKey, false) }));
          patchSession(set, failedKey, {
            error: sendError, deliveryUncertain: uncertain, streaming: false, turnStartedAt: null,
          });
          // A failed launch has no terminal event to drain its queue.
          void get().refreshSessionUsage(failedKey);
          if (!uncertain && !rejectedSize && !recoveryFailed && (!conflict || lifecycle.priorTurnSettled) && !get().bySession[failedKey]?.interrupted) {
            drainQueue(failedKey);
          }
        } else if (uncertain || !options?.onStarted) {
          patchSession(set, failedKey, { error: sendError, deliveryUncertain: uncertain });
        }
      }
      if (options?.onStarted) throw error;
      return false;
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

  // Observe only keys with outstanding preparations. A head can be replaced
  // by a store update outside the queue actions, or leave and return during
  // the same Stop/preset await. Tail mutations preserve the head reference.
  type QueuePreparation = {
    generation: number;
    users: number;
    unsubscribe: () => void;
    drain?: symbol;
    waiting?: PromiseWithResolvers<void>;
  };
  const preparations = new Map<string, QueuePreparation>();
  function trackQueue(key: string) {
    const existing = preparations.get(key);
    if (existing) {
      existing.users++;
      return existing;
    }
    let head = get().bySession[key]?.queue[0];
    const entry: QueuePreparation = {
      generation: 0,
      users: 1,
      unsubscribe: subscribe(() => {
        const next = get().bySession[key]?.queue[0];
        if (next !== head) {
          head = next;
          entry.generation++;
          entry.waiting?.resolve();
        }
      }),
    };
    preparations.set(key, entry);
    return entry;
  }

  function invalidateQueuePreparation(key: string) {
    const entry = preparations.get(key);
    if (!entry) return;
    preparations.delete(key);
    entry.generation++;
    entry.unsubscribe();
    entry.waiting?.resolve();
  }

  /** Automatic drains only run when idle. Explicit requests keep their own
   * ownership across Stop and any earlier drain still resolving its preset. */
  async function drainQueue(key: string, expectedId?: string): Promise<boolean> {
    const s = get();
    const session = s.bySession[key];
    const head = session?.queue[0];
    if (!head || session.loading || s.forkingByKey[key]) return false;
    if (expectedId === undefined) {
      if (session.streaming || s.streamingByKey[key] || preparations.get(key)?.drain) return false;
    } else if (head.id !== expectedId) return false;
    const tab = s.openTabs.find(
      (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
    );
    if (!tab) return false;
    const entry = trackQueue(key);
    const { generation } = entry;
    const owner = watchTab(key);
    const bot = watchSelectedBot(tab.workspacePath, tab.sessionId, tab.engine);
    const isCurrent = () => {
      const state = get();
      const current = state.bySession[key];
      return entry.generation === generation && owner.isCurrent() && bot.isCurrent()
        && current?.queue[0]?.id === head.id && !current.loading && !current.streaming
        && !state.streamingByKey[key] && !state.forkingByKey[key]
        && state.openTabs.some(candidate => keyOfTarget(candidate, null) === key);
    };
    const lock = Symbol();
    const unlock = () => {
      if (entry.drain === lock) {
        entry.drain = undefined;
        entry.waiting?.resolve();
      }
    };
    try {
      if (session.streaming) await interruptByKey(key);
      if (entry.drain) {
        // Keep at most the latest explicit click behind a slow preset.
        entry.waiting?.resolve();
        const waiting = Promise.withResolvers<void>();
        entry.waiting = waiting;
        await waiting.promise;
        if (entry.waiting !== waiting) return false;
        entry.waiting = undefined;
      }
      if (entry.drain || !isCurrent()) return false;
      entry.drain = lock;
      return await sendPrompt(tab, head.text, head.images, {
        computerUse: head.computerUse,
        isCurrent,
        onAccepted: () => {
          // An early terminal event may drain the next item before IPC returns.
          unlock();
          patchSession(set, key, { queue: get().bySession[key].queue.slice(1) });
        },
      }, head);
    } finally {
      unlock();
      bot.release();
      owner.release();
      if (--entry.users === 0 && preparations.get(key) === entry) invalidateQueuePreparation(key);
    }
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
  async function interruptByKey(key: string) {
    cancelRefreshCheck(key);
    // An in-flight send is awaiting plugin beforeTurn hooks: mark it cancelled
    // so its late launch does not start a run the user already stopped.
    const pendingSend = pendingSends.get(key);
    if (pendingSend) {
      pendingSend.cancelled = true;
      pendingSends.delete(key);
    }
    // 停止范围在等待 IPC 前固定，后发轮次不在这次请求内。
    const deadRunIds: string[] = [];
    for (const [runId, routed] of runRouting) {
      if (routed !== key || stoppingRuns.has(runId)) continue;
      deadRunIds.push(runId);
      stoppingRuns.add(runId);
    }
const computerUse = deadRunIds.some(id => ownsComputerUse(get().bySession[key], id));
    // Park the queue while Stop is pending, but keep run ownership until the
    // backend accepts the stop so a rejected request remains retryable.
    patchSession(set, key, { interrupted: true });
    // Registry is keyed by native session id once known; before that the
    // run id routes. Try both.
    const sessionId = key.includes("/") ? key.slice(key.indexOf("/") + 1) : "";
    const hasSessionId = Boolean(sessionId && !key.startsWith("new:"));
    const sessionStop = hasSessionId
      ? ipc.interruptSession(sessionId).then((accepted) => accepted, () => false)
      : Promise.resolve(false);
    // Independent kills, one IPC call per routed run — fired together.
    const runStops = await Promise.all(
      deadRunIds.map((runId) => ipc.interruptSession(runId).then((accepted) => accepted, () => false)),
    );
const acceptedSession = await sessionStop;
    const acceptedRuns = deadRunIds.filter((_runId, index) => runStops[index]);
    const terminalRuns = deadRunIds.filter((runId) => !runRouting.has(runId));
    const completedRuns = new Set([...acceptedRuns, ...terminalRuns]);
    const allRunsComplete = deadRunIds.length > 0 && completedRuns.size === deadRunIds.length;
    const accepted = deadRunIds.length === 0
      ? acceptedSession || Boolean(pendingSend)
      : allRunsComplete || (acceptedSession && deadRunIds.every((runId) => !runRouting.has(runId)));
    const newerRun = [...runRouting].some(([runId, route]) => route === key && !deadRunIds.includes(runId));
    for (const runId of acceptedRuns) settleInterruptedRun(key, runId);
    for (const runId of terminalRuns) settleInterruptedRun(key, runId);
    const stillRunning = deadRunIds.some((runId) => runRouting.has(runId)) || Boolean(pendingSends.get(key));
    if (accepted && !stillRunning && !newerRun) {
      settleInterruptedSession(key);
    } else if (stillRunning) {
      patchSession(set, key, { interrupted: false });
    }
    for (const runId of deadRunIds) stoppingRuns.delete(runId);
    if (computerUse) releaseComputerUseIfIdle(get());
    if (!accepted) throw new Error("run_stop_failed");
    // Refresh without holding Stop: the read can take three loads with
    // backoff, and Stop must complete immediately (every other caller
    // fires and forgets).
    void get().refreshSessionUsage(key);
  }

  return {
    invalidateQueuePreparation,
    drainQueue,
    markUnseenIfBackground,

    send: async (prompt, images, options, target) => {
      const session = target === undefined ? get().active : target;
      return session ? sendPrompt(session, prompt, images, options) : false;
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
      if (s.streamingByKey[key]) return false; // a turn is already running
      const messages = s.bySession[key]?.messages ?? [];
      const lastUser = [...messages].reverse().find((m) => m.role === "user");
      if (!lastUser) return false;
      const tab =
        s.openTabs.find(
          (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
        ) ?? (keyOfTarget(null, s.active) === key ? s.active : null);
      if (!tab) return false;
      return sendPrompt(tab, lastUser.text, lastUser.images ?? [], {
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
                  queuedAt: Date.now(),
                  computerUse: options?.computerUse === true,
                },
              ],
            },
          },
        };
      });
    },

    editQueued: (id, key) => {
      const state = get();
      const session = state.bySession[key];
      const item = session?.queue.find((row) => row.id === id);
      if (!item) return false;
      if (state.drafts[key] || state.composerAttachments[key]?.images.length) {
        state.setSessionError(key, i18n.t("chat.queuedEditDraftBusy"));
        return false;
      }
      // Replace the draft and retire its pending uploads in one transition.
      const { composerAttachments, composerAttachmentMoves } = dropComposerState(state, [key]);
      set({
        bySession: { ...state.bySession, [key]: { ...session, queue: session.queue.filter((row) => row !== item) } },
        drafts: { ...state.drafts, [key]: item.computerUse ? "/ccgui-cua " + item.text : item.text },
        composerAttachmentMoves,
        composerAttachments: item.images.length
          ? { ...composerAttachments, [key]: { ...EMPTY_ATTACHMENTS, images: item.images } }
          : composerAttachments,
      });
      return true;
    },

    removeQueued: (id, key) => {
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return;
      set((s) => {
        const prev = s.bySession[targetKey];
        if (!prev) return {};
        return {
          bySession: {
            ...s.bySession,
            [targetKey]: {
              ...prev,
              queue: prev.queue.filter((item) => item.id !== id),
            },
          },
        };
      });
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
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return false;
      const session = get().bySession[targetKey];
      const item = session?.queue.find((entry) => entry.id === id);
      if (!item || !session) return false;
      // Capture the generation after promoting the chosen item, before Stop.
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
      return drainQueue(targetKey, id);
    },

    interrupt: async (target, runId) => {
      if (runId !== undefined) return interruptOwnedRun(runId);
      const key = keyOfTarget(target === undefined ? get().active : target, null);
      if (!key) return;
      await interruptByKey(key);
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
      const targetTab =
        openTabs.find(
          (t) =>
            sessionKey(t.engine, t.sessionId, t.workspacePath) === targetKey,
        ) ?? active;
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
        patchSession(set, targetKey, { compaction: null });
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

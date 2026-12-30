import { normalizeWindowsFileMentions } from "@/components/application/ai-chat/file-tags";
import { watchDraft, watchTab } from "./ownership";
import { sendSizeError, REWIND_ATTACHMENTS_ID, REWIND_CONTEXT_ID } from "./rewind-context";
import { rememberSelection } from "./selection-persistence";
import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { newId } from "@/lib/id";
import i18n from "@/lib/i18n";
import { sessionKey, type ActiveSession } from "./persistence";
import {
  EMPTY_SESSION,
  type QueuedMessage,
  patchSession,
  resolveLaunchModel,
  resolveSessionEffort,
  resolveSessionProvider,
  routeRun,
  routedRunsFor,
  runRouting,
  settledRuns,
  setSessionFlag,
  trackUnackedSend,
  untrackRun,
} from "./stream";
import { EMPTY_ATTACHMENTS, mergeAttachments } from "./attachments";
import { releaseComputerUseIfIdle, setComputerUseShortcut } from "./computer-use";
import { computerUseRefusalKey } from "../computer-use";
import type { SendOptions } from "./types";
import { effectivePermission } from "./permissions";
import { buildBotBlock, hasAgentBlock } from "../components/agent-block";
import { watchSelectedBot, clearSelectedBot, freezeSelectedBotBlock, getSelectedBot } from "@/features/bots/selected-bot";
import { buildBotPromptBlock } from "@/features/bots/bot-block";
import { engineSupportsMemory } from "@/features/bots/memory";
import { botById } from "@/features/bots/bot-store";
import { assembleBotPrompt, builtInBotShell } from "@/features/bots/bot-prompt";
import { appendCommittedRows, hasUnsentInput, historyRoute, matchesHistorySource } from "./session-utils";
import { prepareSessionContributions, sessionContributionScope } from "./session-contributions";
import { workspaceMetadata } from "./lifecycle";
import {
  collectBeforeTurnContributions,
  dispatchTurnStarted,
  isInternalMessageCaptureActive,
  runBeforeSwitch,
} from "@/features/plugins/runtime/hooks";
import type { RuntimeSwitchEvent } from "@ccgui/plugin-sdk";
import type { ChatStore } from "./types";
import type { MessagingDeps } from "./messaging";
import type { EngineEventDeps } from "./engine-events";
import { acceptLaunch } from "./message-ack";
import { isResumeNudgeRow } from "../internal-rows";

export type SendPrompt = (
  tab: ActiveSession,
  prompt: string,
  images: string[],
  options?: SendOptions,
  queued?: QueuedMessage,
) => Promise<boolean>;

export interface PendingSend {
  cancelled: boolean;
  runId: string;
  stopping?: Promise<unknown>;
}

export interface SendContext extends Pick<MessagingDeps, "get" | "set"> {
  events: typeof import("./engine-events");
  replayDeps: EngineEventDeps;
  computerUseRows: WeakSet<object>;
  pendingSends: Map<string, PendingSend>;
  retryInterrupt: (runId: string) => Promise<void>;
  preparingDrafts: Map<string, () => boolean>;
  drainQueue: (key: string) => void;
}

function resolveSelection({ get }: SendContext, tab: ActiveSession, key: string) {
  const { engine } = tab;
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
  const effort =
    resolveSessionEffort(tab, get().bySession[key], get().efforts[engine]) ??
    null;
  const provider =
    resolveSessionProvider(
      tab,
      get().bySession[key],
      get().providers[engine],
    ) ?? null;
  if (tab.sessionId) rememberSelection(engine, tab.sessionId, { model, effort, provider });
  return { model, effort, provider };
}

function beginTurn(
  context: SendContext,
  tab: ActiveSession,
  composerText: string,
  prompt: string,
  images: string[],
  presetBlock: string | undefined,
  selectedBot: ReturnType<typeof getSelectedBot>,
  agentResolveError: string | null,
  options?: SendOptions,
  queued?: QueuedMessage,
) {
  const { set, get, pendingSends, computerUseRows } = context;
  const engine = tab.engine;
  // A plugin's fresh run must never share the composer's pending state,
  // even while the backend has not assigned its native id.
  const independent = tab.sessionId === null && options?.allowRewindContext === false;
  const isolatedId = independent ? newId() : null;
  const key = isolatedId ? `run:${isolatedId}` : sessionKey(engine, tab.sessionId, tab.workspacePath);
  const session = get().bySession[key];
  if (get().forkingByKey[key]) return null;
  const useRewind = options?.allowRewindContext !== false;
  const continuation = useRewind && tab.sessionId === null ? session?.continuation : undefined;
  const rewindAttachments = useRewind && Boolean(session?.rewindAttachments);
  const sizeError = sendSizeError(prompt, images, rewindAttachments, !!presetBlock);
  if (sizeError) {
    const error = i18n.t(sizeError);
    patchSession(set, key, { error });
    if (options?.onStarted) throw new Error(error);
    return null;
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
    return null;
  }
  const listedSource = tab.sessionId
    ? historyRoute(get(), engine, tab.sessionId, tab.workspacePath)
    : undefined;
  const cached = get().bySession[key];
  // Bot resolution may have awaited IPC after the user clicked "send now".
  if (queued && (cached?.queue[0] !== queued || cached.streaming || cached.loading || get().streamingByKey[key])) return null;
  const existingSource = cached?.historySource;
  if (listedSource?.remotePathConflict || (listedSource?.remote && existingSource?.pendingWorkspaceId)) {
    set({ actionError: i18n.t("chat.exportMarkdown.sourceError") });
    return null;
  }
  if (listedSource && cached && !matchesHistorySource(listedSource, existingSource)) {
    if (hasUnsentInput(get(), key)) {
      set({ actionError: i18n.t("chat.sessionUnsentSourceChanged") });
      return null;
    }
    if (cached.streaming || cached.loading || get().streamingByKey[key]) {
      set({ actionError: i18n.t("chat.exportMarkdown.sourceError") });
      return null;
    }
    set((s) => ({ bySession: { ...s.bySession, [key]: { ...EMPTY_SESSION, historySource: listedSource, historyEvicted: true } } }));
  }
  if (!listedSource && existingSource && (existingSource.remote || existingSource.workspacePath !== tab.workspacePath ||
      get().sessions.some(row => row.engine === engine && row.sessionId === tab.sessionId))) {
    set({ actionError: i18n.t("chat.exportMarkdown.sourceError") });
    return null;
  }
  // Commit the prepared selection only after ownership and size checks.
  // Clearing an unavailable selection invalidates its lease by design.
  if (agentResolveError) clearSelectedBot(tab.workspacePath, tab.sessionId, tab.engine);
  else if (presetBlock && !selectedBot?.block) {
    freezeSelectedBotBlock(tab.workspacePath, tab.sessionId, presetBlock, tab.engine);
  }
  options?.onAccepted?.();
  const { model, effort, provider } = resolveSelection(context, tab, key);
  // Optimistic user message.
  const workspace = workspaceMetadata(get().workspaces, tab.workspacePath);
  const hookRunId = newId();
  const priorRoutes = new Set(routedRunsFor(key));
  // 队列可能在上次 IPC 回执之前启动。替换当前指针不等于用户按下停止。
  const pendingSend: PendingSend = { cancelled: false, runId: hookRunId };
  pendingSends.set(key, pendingSend);
  // Until the host acknowledges the send, it does not know this run, and a
  // refresh must not read an empty liveRuns answer as "the turn is gone".
  const releaseUnacked = trackUnackedSend(key, hookRunId);
  // Optimistic user message, right away: the hooks below can take up to
  // their timeout, and the turn must be visible (and stoppable) meanwhile.
  set((s) => ({
    streamingByKey: setSessionFlag(s.streamingByKey, key, true),
  }));
  // A second turn can start before the scanner replaces the optimistic row.
  // Keep the original registration until we see a real transcript.
  const historySource = !tab.sessionId
    ? { workspacePath: workspace.path, pendingWorkspaceId: workspace.id }
    : listedSource && (listedSource.filePath || listedSource.remote)
      ? {
          workspacePath: listedSource.workspacePath,
          remote: listedSource.remote,
          remotePath: listedSource.remotePath,
          filePath: listedSource.filePath,
        }
      : existingSource?.workspacePath === tab.workspacePath
        ? existingSource
        : { workspacePath: tab.workspacePath };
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
      historySource,
      observedTurn: undefined,
      error: null,
      codexProviderConflict: undefined,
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
  return {
    context, tab, composerText, prompt, images, options,
    independent, isolatedId, rewindAttachments, continuation, queued,
    engine, key, workspace, hookRunId, priorRoutes, pendingSend,
    releaseUnacked, optimisticRow, model, effort, provider,
  };
}

export type PreparedTurn = NonNullable<ReturnType<typeof beginTurn>>;

// Only the original row belongs to this request. An automatic reply or a
// newly drained queue item may already follow it when the rejection lands.
function withdrawUnsent(turn: PreparedTurn, target: string, rejectedInput = false) {
  const { context: { get, set }, pendingSend, optimisticRow, options, composerText, images } = turn;
  if (!optimisticRow || (pendingSend.cancelled && !rejectedInput)) return;
  const restoreQueue = rejectedInput ? turn.queued : undefined;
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

function abandonedDuringPreparation(turn: PreparedTurn) {
  const { context: { pendingSends }, pendingSend, key, releaseUnacked, options } = turn;
  if (!pendingSend.cancelled && pendingSends.get(key) === pendingSend) return false;
  if (pendingSends.get(key) === pendingSend) pendingSends.delete(key);
  releaseUnacked();
  withdrawUnsent(turn, key);
  if (options?.onStarted) throw new Error("CCGUI_FOLLOWUP_CHANGED");
  return true;
}

// A pending switch prepares its handoff in beforeSwitch, which must run
// before the turn's contributions are collected so the first target turn
// carries the handoff (and not the second one).
function switchForTurn(
  { engine, tab, workspace, hookRunId }: PreparedTurn,
  pendingSwitch: ChatStore["pendingRuntimeSwitch"],
): RuntimeSwitchEvent | null {
  if (
    pendingSwitch &&
    pendingSwitch.targetEngine === engine &&
    pendingSwitch.workspacePath === tab.workspacePath
  ) {
    return {
      switchId: hookRunId,
      sourceEngine: pendingSwitch.sourceEngine,
      targetEngine: pendingSwitch.targetEngine,
      sourceSessionId: pendingSwitch.sourceSessionId,
      targetSessionId: tab.sessionId,
      workspace,
      occurredAt: new Date().toISOString(),
    };
  }
  return null;
}

function registerLaunch(
  turn: PreparedTurn,
  scope: string,
  beforeTurn: Awaited<ReturnType<typeof collectBeforeTurnContributions>>,
  agentResolveError: string | null,
) {
  const { context: { get, set, events }, key, tab, hookRunId, engine, workspace, options } = turn;
  const { independent } = turn;
  const { registerPendingRunLifecycle, reapOrphanedRuns } = events;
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
    codexInput: engine === "codex" && tab.sessionId && turn.optimisticRow &&
      !options?.nativeCompact && !options?.onStarted && !options?.computerUse &&
      !hasAgentBlock(turn.composerText) && !isResumeNudgeRow(turn.optimisticRow)
      ? { row: turn.optimisticRow, text: turn.composerText, images: turn.images } : undefined,
    engine,
    computerUse: options?.computerUse === true,
    sessionId: tab.sessionId,
    workspace,
    captures: beforeTurn.internalMessageCaptures.filter(isInternalMessageCaptureActive),
    initialSelection: tab.sessionId ? undefined : {
      model: turn.model, effort: turn.effort, provider: turn.provider,
    },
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
  return { promptContributions, lifecycle, settleLaunch };
}

export type RegisteredLaunch = ReturnType<typeof registerLaunch>;

function startTurn(
  turn: PreparedTurn,
  { promptContributions }: RegisteredLaunch,
  memoryBot: string | null,
) {
  const { context: { get }, tab, hookRunId, engine, workspace, prompt, images, options, model, effort, provider } = turn;
  const { rewindAttachments, continuation } = turn;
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
  return ipc.sendMessage({
    runId: hookRunId,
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
    memoryBot,
  });
}

function rejectTurn(
  turn: PreparedTurn,
  { settleLaunch, lifecycle }: RegisteredLaunch,
  error: unknown,
): false {
  const { context, pendingSend, hookRunId, key, priorRoutes, options } = turn;
  const { get, set, pendingSends, drainQueue, events: { finishRunLifecycle, dropRunUsage } } = context;
  if (pendingSend.cancelled) finishRunLifecycle(hookRunId, "cancelled");
  else finishRunLifecycle(hookRunId, "failed", String(error));
  settleLaunch();
  // An authoritative terminal event already completed this turn. Its
  // late transport error must not fail another turn using the same key.
  if (settledRuns.has(hookRunId)) return false;
  const failedKey = runRouting.get(hookRunId) ?? key;
  runRouting.delete(hookRunId);
  const conflict = String(error).includes("CCGUI_FOLLOWUP_CHANGED");
  const uncertain = String(error).includes("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
  const recoveryFailed = (error instanceof Error ? error.message : error) === "CCGUI_CODEX_HISTORY_RECOVERY_FAILED";
  const detail = errorText(error);
  const rejectedInput = detail === "send_images_too_large" || detail === "send_prompt_too_large"
    || detail === "session image is unavailable";
  const sendError = uncertain ? i18n.t("chat.followupDeliveryUnknown")
    : conflict ? i18n.t("chat.followupChanged")
    : detail === "send_images_too_large" ? i18n.t("chat.sendImagesTooLarge")
    : detail === "send_prompt_too_large" ? i18n.t("chat.promptTooLarge")
    : detail === "session image is unavailable" ? i18n.t("chat.sendImageUnavailable")
    : recoveryFailed ? detail : String(error);
  const resumed = routedRunsFor(failedKey).some(id => !priorRoutes.has(id));
  // A session event can rekey this run and free the pending key before
  // invoke rejects. Only the owner of that native turn may settle it.
  const nativeOwner = failedKey !== key && !resumed && !pendingSends.has(failedKey)
    && get().bySession[failedKey]?.streaming;
  // A failed Stop records intent, but the launch still owns its receipt.
  // Confirmed stops already returned via settledRuns above.
  const ownsSend = failedKey === key ? pendingSends.get(key) === pendingSend : nativeOwner;
  if (!uncertain && (rejectedInput || !ownsSend || conflict || recoveryFailed || resumed || lifecycle.priorTurnSettled || options?.onStarted)) {
    // Only definite validation failures can return the exact queued
    // object for a manual retry without risking duplicate delivery.
    withdrawUnsent(turn, failedKey, rejectedInput);
  }
  untrackRun(hookRunId);
  dropRunUsage(hookRunId);
  if (options?.computerUse) releaseComputerUseIfIdle(get());
  if (ownsSend) {
    if (!resumed) {
      set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, failedKey, false) }));
      patchSession(set, failedKey, {
        error: sendError, deliveryUncertain: uncertain, streaming: false, turnStartedAt: null,
      });
      // A failed launch has no terminal event to drain its queue.
      void get().refreshSessionUsage(failedKey);
      if (!pendingSend.cancelled && !uncertain && !rejectedInput && !recoveryFailed &&
          (!conflict || lifecycle.priorTurnSettled) && !get().bySession[failedKey]?.interrupted) {
        drainQueue(failedKey);
      }
    } else if (uncertain || !options?.onStarted) {
      patchSession(set, failedKey, { error: sendError, deliveryUncertain: uncertain });
    }
  }
  if (options?.onStarted) throw error;
  return false;
}

function botSelection({ get }: SendContext, tab: ActiveSession, options?: SendOptions) {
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
  return { pinnedBot, selectedBot, memoryBot: memoryToolAvailable ? pinnedBot.id : null, memoryToolAvailable };
}

/**
 * Send a prompt to a specific tab. Unlike the public `send` action this is
 * not bound to the active session, so the queue can drain on a background
 * tab after its turn finishes there.
 */
export async function sendPrompt(
  context: SendContext,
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
  const { get, pendingSends, events, replayDeps, preparingDrafts } = context;
  const { selectedBot, pinnedBot, memoryBot, memoryToolAvailable } = botSelection(context, tab, options);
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
  const turn = beginTurn(context, tab, composerText, prompt, images, presetBlock, selectedBot, agentResolveError, options, queued);
  if (!turn) return false;
  const { key, engine, hookRunId, workspace, pendingSend, releaseUnacked } = turn;
  const { independent, isolatedId } = turn;
  const pendingSwitch = independent ? null : get().pendingRuntimeSwitch;
  const switchEvent = switchForTurn(turn, pendingSwitch);
  if (switchEvent) {
    await runBeforeSwitch(switchEvent);
    if (abandonedDuringPreparation(turn)) return false;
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
  if (abandonedDuringPreparation(turn)) return false;
  const launch = registerLaunch(turn, scope, beforeTurn, agentResolveError);
  try {
    const result = await startTurn(turn, launch, memoryBot);
    // Do not rekey the provisional route underneath an in-flight Stop.
    if (pendingSend.stopping) await pendingSend.stopping;
    const accepted = acceptLaunch(turn, launch, result, pendingSwitch, switchEvent);
    if (accepted === "interrupt") {
      await context.retryInterrupt(result.runId);
      return false;
    }
    return accepted;
  } catch (error) {
    return rejectTurn(turn, launch, error);
  } finally {
    releaseUnacked();
    if (pendingSends.get(key) === pendingSend) pendingSends.delete(key);
    events.replayUnclaimedEvents(replayDeps);
  }
}

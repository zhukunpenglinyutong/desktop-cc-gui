import { rememberSelection } from "./selection-persistence";
import { pasteForSend } from "@/components/application/ai-chat/pasted-text-mention";
import { ipc, type Message } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { newId } from "@/lib/id";
import i18n from "@/lib/i18n";
import { sessionKey, type ActiveSession } from "./persistence";
import {
  EMPTY_SESSION,
  deliveryPending,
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
import { buildBotBlock, hasAgentBlock, frameLegacyAgentBlock, isFramedAgentBlock, stripAppendedAgentBlock } from "../components/agent-block";
import { clearSelectedBot, freezeSelectedBotBlock, getSelectedBot } from "@/features/bots/selected-bot";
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
import { acceptLaunch, watchMissingReceipt } from "./message-ack";
import { isResumeNudgeRow } from "../internal-rows";

export type SendPrompt = (
  tab: ActiveSession,
  prompt: string,
  images: string[],
  options?: SendOptions,
  queued?: QueuedMessage,
) => Promise<boolean>;

/** Only local user input is retryable. Never retain the assembled prompt,
 * a resolved permission, or a plugin callback as the retry source. */
export interface RetryEntry {
  confirmed: boolean;
  input?: null | {
    text: string;
    images: string[];
    options: Pick<SendOptions, "draftText" | "computerUse" | "pastedTexts">;
  };
}

export interface SendContext extends Pick<MessagingDeps, "get" | "set" | "loadHistoryPage"> {
  events: typeof import("./engine-events");
  replayDeps: EngineEventDeps;
  retryRows: WeakMap<Message, RetryEntry>;
  acceptUserRow: (key: string, row: Message, forkText?: string) => void;
  pendingSends: Map<string, { cancelled: boolean; runId: string }>;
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
  options?: SendOptions,
  queued?: QueuedMessage,
) {
  const { set, get, pendingSends } = context;
  const engine = tab.engine;
  const key = sessionKey(engine, tab.sessionId, tab.workspacePath);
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
  if (deliveryPending(cached)) return null;
  // Bot resolution may have awaited IPC after the user clicked "send now".
  if (queued && (!cached?.queue.includes(queued) || cached.streaming)) return null;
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
  const { model, effort, provider } = resolveSelection(context, tab, key);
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
        ...(options?.hostAppendedBot ? { forkText: stripAppendedAgentBlock(prompt).trimEnd(), hostAppendedBot: true } : {}),
        ts: new Date().toISOString(),
        images: images.length ? [...images] : undefined,
      },
    ],
    {
      streaming: true,
      ...(queued && { queue: cached.queue.filter(item => item !== queued) }),
      historySource,
      observedTurn: undefined,
      error: null,
      codexProviderConflict: undefined,
      deliveryUncertain: false,
      deliveryRunId: undefined,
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
    },
  );
  const optimisticRow = get().bySession[key]?.messages.at(-1);
  return {
    context, tab, composerText, draftText: options?.draftText ?? composerText, prompt, images, options,
    engine, key, workspace, hookRunId, priorRoutes, pendingSend,
    releaseUnacked, optimisticRow, model, effort, provider,
  };
}

export type PreparedTurn = NonNullable<ReturnType<typeof beginTurn>>;

// Only the original row belongs to this request. An automatic reply or a
// newly drained queue item may already follow it when the rejection lands.
function withdrawUnsent(turn: PreparedTurn, target: string) {
  const { context: { get, set }, pendingSend, optimisticRow, options, draftText, images } = turn;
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
  const originals = referencedPastes(options, draftText);
  state.setDraft(target, [draftText, state.drafts[target]].filter(Boolean).join("\n"));
  if (images.length || originals.length) {
    state.setComposerAttachments(target, mergeAttachments(
      { ...EMPTY_ATTACHMENTS, images, ...(originals.length ? { pastedTexts: Object.fromEntries(originals) } : {}) }, state.composerAttachments[target] ?? EMPTY_ATTACHMENTS,
    ));
  }
}

function abandonedDuringPreparation(turn: PreparedTurn) {
  const { context: { pendingSends }, pendingSend, key, releaseUnacked, options } = turn;
  if (!pendingSend.cancelled && pendingSends.get(key) === pendingSend) return false;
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
    priorTurnSettled: false,
    receivedOutput: false,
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

function referencedPastes(options: SendOptions | undefined, text: string) {
  return Object.entries(options?.pastedTexts ?? {}).filter(([mention]) => text.includes(mention));
}

const MAX_RETRY_PASTE_BYTES = 2 * 1024 * 1024;

function rememberRetry(turn: PreparedTurn, originals: ReturnType<typeof referencedPastes>) {
  const { optimisticRow: row, context, composerText, draftText, images, options } = turn;
  if (!row) return;
  const entry: RetryEntry = { confirmed: false };
  context.retryRows.set(row, entry);
  // Even an unavailable snapshot marks a local row. Never fall back to
  // its model text if the budget is exceeded or the host owns the input.
  if (options?.onStarted || options?.nativeCompact) {
    entry.input = null;
    return;
  }
  const encoder = new TextEncoder();
  const size = (s: string) => encoder.encode(s).byteLength;
  // The row already owns its text and image path strings. Count additional
  // strings held by the retry, including mention keys and literal padding.
  let bytes = composerText === row.text ? 0 : size(composerText);
  if (draftText !== composerText) bytes += size(draftText);
  if (bytes > MAX_RETRY_PASTE_BYTES) return;
  for (const [mention, paste] of originals) {
    bytes += size(mention) + size(paste.inserted) + size(paste.original);
    if (bytes > MAX_RETRY_PASTE_BYTES) return;
  }
  entry.input = {
    text: composerText,
    images: [...images],
    options: {
      draftText,
      computerUse: options?.computerUse === true,
      ...(originals.length > 0 && { pastedTexts: structuredClone(Object.fromEntries(originals)) }),
    },
  };
}

function startTurn(
  turn: PreparedTurn,
  { promptContributions }: RegisteredLaunch,
  memoryBot: string | null,
) {
  const { context: { get }, tab, hookRunId, engine, workspace, prompt, images, options, model, effort, provider } = turn;
  const originals = referencedPastes(options, turn.composerText)
    .map(([mention, paste]): [string, typeof paste] => [mention, pasteForSend(mention, paste)]);
  rememberRetry(turn, originals);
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
    promptContributions,
    ...(originals.length ? { pastedTexts: Object.fromEntries(originals) } : {}),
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
  // A terminal may precede either a receipt or a disconnect. Release the
  // deferred hook without turning a completed run into a failed launch.
  if (settledRuns.has(hookRunId)) {
    if (turn.optimisticRow && !pendingSend.cancelled) context.acceptUserRow(key, turn.optimisticRow);
    settleLaunch();
    return false;
  }
  const receiptLost = error instanceof Error && "code" in error && error.code === "CCGUI_SEND_DELIVERY_UNKNOWN";
  if (!pendingSend.cancelled && (receiptLost || lifecycle.receivedOutput)) {
    // Keep routing by the requested run ID. The numeric socket request
    // ID is gone and will never supply a replacement native ID.
    context.events.bindRunLifecycle(hookRunId, hookRunId);
    settleLaunch();
    watchMissingReceipt(context, hookRunId, turn.optimisticRow);
    if (options?.onStarted) throw error;
    return false;
  }
  if (pendingSend.cancelled) finishRunLifecycle(hookRunId, "cancelled");
  else finishRunLifecycle(hookRunId, "failed", String(error));
  settleLaunch();
  const failedKey = runRouting.get(hookRunId) ?? key;
  runRouting.delete(hookRunId);
  const conflict = String(error).includes("CCGUI_FOLLOWUP_CHANGED");
  const uncertain = String(error).includes("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
  const recoveryFailed = (error instanceof Error ? error.message : error) === "CCGUI_CODEX_HISTORY_RECOVERY_FAILED";
  const sendError = uncertain ? i18n.t("chat.followupDeliveryUnknown")
    : conflict ? i18n.t("chat.followupChanged") : recoveryFailed ? errorText(error) : String(error);
  const resumed = routedRunsFor(failedKey).some(id => !priorRoutes.has(id));
  // A session event can rekey this run and free the pending key before
  // invoke rejects. Only the owner of that native turn may settle it.
  const nativeOwner = failedKey !== key && !resumed && !pendingSends.has(failedKey)
    && get().bySession[failedKey]?.streaming;
  const ownsSend = !pendingSend.cancelled && (
    failedKey === key ? pendingSends.get(key) === pendingSend : nativeOwner
  );
  if (!uncertain) withdrawUnsent(turn, failedKey);
  untrackRun(hookRunId);
  dropRunUsage(hookRunId);
  if (options?.computerUse && !pendingSend.cancelled) releaseComputerUseIfIdle(get());
  if (ownsSend) {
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
  return false;
}

function builtInBlock(resolved: Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>) {
  return buildBotBlock({
    name: resolved.name,
    icon: resolved.icon ?? undefined,
    body: assembleBotPrompt({
      bot: builtInBotShell(resolved.name, resolved.prompt),
    }).text,
  });
}

function botSelection({ get }: SendContext, tab: ActiveSession) {
  const selectedBot = getSelectedBot(tab.workspacePath, tab.sessionId);
  // 记忆工具每次发送都要重新挂载（每次发送都是一个新进程）；冻结的只是
  // 提示词。能挂的条件：选中了自定义 Bot、它开着记忆、这个引擎支持 MCP。
  const pinnedBot = selectedBot ? botById(selectedBot.id) : null;
  const memoryToolAvailable =
    pinnedBot !== null &&
    pinnedBot.memory.enabled !== false &&
    engineSupportsMemory(get().engines, tab.engine);
  return { selectedBot, memoryBot: memoryToolAvailable ? pinnedBot.id : null, memoryToolAvailable };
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
  if (deliveryPending(context.get().bySession[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)])) return false;
  const composerText = prompt;
  // A pinned bot's assembled prompt rides along as a tail block the
  // transcript keeps (the bubble strips it back out for display). Slash
  // prompts ("/compact") never get it. Grant retries enter here with
  // original input and use the currently selected bot.
  //
  // The block is frozen on first send: the rest of this session reuses that
  // exact text, so editing the bot mid-conversation cannot change a prompt
  // the model has already been primed with (and the prefix cache holds).
  const { get, pendingSends, events, replayDeps } = context;
  const { selectedBot, memoryBot, memoryToolAvailable } = botSelection(context, tab);
  // Built-in resolve failures are re-flagged after the optimistic-turn
  // patch below (which resets `error` for the new turn).
  let agentResolveError: string | null = null;
  let hostAppendedBot = options?.hostAppendedBot === true;
  if (selectedBot && !prompt.startsWith("/") && !hasAgentBlock(prompt)) {
    if (selectedBot.block) {
      prompt += isFramedAgentBlock(selectedBot.block)
          ? selectedBot.block
          : frameLegacyAgentBlock(selectedBot.block);
        hostAppendedBot = true;
    } else if (selectedBot.source === "builtIn") {
      // Built-in picks store no prompt: resolve the current catalog prompt
      // at send time. A since-disabled catalog entry fails the resolve —
      // drop the stale pin, surface the session error banner, and still
      // send the bare text.
      try {
        const resolved = await ipc.resolveEnabledBuiltInAgent(selectedBot.id);
        const block = builtInBlock(resolved);
        freezeSelectedBotBlock(tab.workspacePath, tab.sessionId, block);
        prompt += `\n\n${block}`;
        hostAppendedBot = true;
      } catch {
        clearSelectedBot(tab.workspacePath, tab.sessionId);
        agentResolveError = i18n.t("chat.agentUnavailable");
      }
    } else {
      const bot = botById(selectedBot.id);
      if (bot) {
        const block = await buildBotPromptBlock(bot, { memoryToolAvailable });
        freezeSelectedBotBlock(tab.workspacePath, tab.sessionId, block);
        prompt += `\n\n${block}`;
        hostAppendedBot = true;
      } else {
        // The bot was deleted between picking and sending. Say so instead
        // of silently sending a bare prompt the user did not ask for.
        clearSelectedBot(tab.workspacePath, tab.sessionId);
        agentResolveError = i18n.t("chat.botUnavailable");
      }
    }
  }
  if (hostAppendedBot) options = { ...options, hostAppendedBot };
  const turn = beginTurn(context, tab, composerText, prompt, images, options, queued);
  if (!turn) return false;
  const { key, engine, hookRunId, workspace, pendingSend, releaseUnacked } = turn;
  const pendingSwitch = get().pendingRuntimeSwitch;
  const switchEvent = switchForTurn(turn, pendingSwitch);
  if (switchEvent) {
    await runBeforeSwitch(switchEvent);
    if (abandonedDuringPreparation(turn)) return false;
  }
  const scope = sessionContributionScope(engine, tab.sessionId, tab.workspacePath);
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
    const accepted = acceptLaunch(turn, launch, result, pendingSwitch, switchEvent);
    if (accepted === "interrupt") {
      await ipc.interruptSession(result.runId).catch(() => false);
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

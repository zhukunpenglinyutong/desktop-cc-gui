import { sessionProvider, sessionLaunchModel } from "./selection";
import { confirmedBinding, noteFirstBinding } from "./selection-persistence";
import { beginPreparation, finishPreparation } from "./engine-lifecycle";
import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { newId } from "@/lib/id";
import i18n from "@/lib/i18n";
import { persistTabs, sessionKey, type ActiveSession } from "./persistence";
import {
  EMPTY_SESSION,
  type QueuedMessage,
  patchSession,
  detachPendingLaunch,
  releaseDetachedLaunch,
  resolveSessionEffort,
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
import { acceptLaunch } from "./message-ack";
import { isResumeNudgeRow } from "../internal-rows";

type TurnOptions = SendOptions & { sendNow?: boolean };

export type SendPrompt = (
  tab: ActiveSession,
  prompt: string,
  images: string[],
  options?: TurnOptions,
  queued?: QueuedMessage,
) => Promise<boolean>;

export interface SendContext extends Pick<MessagingDeps, "get" | "set" | "subscribe"> {
  events: typeof import("./engine-events");
  replayDeps: EngineEventDeps;
  computerUseRows: WeakSet<object>;
  pendingSends: Map<string, {
    key: string; cancelled: boolean; preparing: boolean; runId: string; withdrawPreparation: () => void;
  }>;
  drainQueue: (key: string, completedRunId?: string) => void;
}

function resolveSelection({ get, set }: SendContext, tab: ActiveSession, key: string, launchId: string) {
  const { engine } = tab;
  const state = get();
  const provider = sessionProvider(state, tab) ?? null;
  const storedProvider = (id: string) => get().sessions.find(
    session => session.engine === engine && session.sessionId === id && session.workspacePath === tab.workspacePath,
  )?.provider;
  const storedProviderBefore = tab.sessionId
    ? storedProvider(tab.sessionId) ?? (provider && confirmedBinding(key, provider) ? provider : undefined)
    : undefined;
  const selector = sessionLaunchModel(state, tab);
  const model = selector || null;
  async function bindFirstProvider(sessionId: string, providerId: string) {
    const nativeKey = sessionKey(engine, sessionId, tab.workspacePath);
    // Another window can commit a switch before its session refresh reaches
    // us. Only the winning insert may write the initial model.
    try {
      const inserted = await ipc.bindSessionProviderIfAbsent(engine, sessionId, providerId, selector ?? null);
      const state = get();
      const current = state.openTabs.find(t => t.engine === engine && t.sessionId === sessionId &&
        t.workspacePath === tab.workspacePath && (tab.sessionId !== null || t.launchId === launchId));
      if (!inserted || (current && !state.archivedSessionKeys[nativeKey] && storedProvider(sessionId) == null &&
          sessionProvider(state, current) === providerId)) {
        noteFirstBinding(nativeKey, providerId, inserted);
      }
      if (inserted) return;
    } catch (error) {
      noteFirstBinding(nativeKey, providerId, false);
      // The host already accepted the turn. A metadata error must not
      // reject the send or make the queue advance a second time.
      set({ actionError: errorText(error) });
    }
    // The write may have lost to another window, even if the receipt failed.
    try {
      await get().refreshSessions();
    } catch (error) {
      set({ actionError: errorText(error) });
    }
  }
  // Remember what this session runs, spelled as the picker spells it: the
  // engine's own transcript keeps only the bare model name, so this record
  // is what a restart or another client reads back (see
  // ipc.rememberSessionModel). First bindings carry the model at ACK or
  // native session adoption instead.
  if (selector !== undefined && tab.sessionId && (!provider || storedProviderBefore === provider)) {
    const write = provider
      ? ipc.rememberSessionModel(engine, tab.sessionId, selector, provider)
      : ipc.rememberSessionModel(engine, tab.sessionId, selector);
    void write.catch(error => set({ actionError: errorText(error) }));
  }
  const effort =
    resolveSessionEffort(tab, get().bySession[key], get().efforts[engine]) ??
    null;
  // Remember the level the way the model is remembered: the picker follows
  // the session, so a reopened session — here, in another window, or on the
  // phone — keeps running the level it ran instead of the engine default.
  if (effort && tab.sessionId) {
    void ipc.rememberSessionEffort?.(engine, tab.sessionId, effort)?.catch(() => {});
  }
  return { model, selector, effort, provider, storedProvider, storedProviderBefore, bindFirstProvider };
}

// The pending key is reusable. Follow the same open tab through a channel
// change and its next adoption, but never past a close and reopen.
function trackLaunchTab({ get, subscribe }: SendContext, tab: ActiveSession, runId: string) {
  let tabs = get().openTabs;
  let owner = tabs.find(item => item.launchId === runId);
  const unsubscribe = owner ? subscribe(() => {
    if (!owner || get().openTabs === tabs) return;
    tabs = get().openTabs;
    const { sessionId, launchId } = owner;
    owner = tabs.find(t => t.engine === tab.engine && t.workspacePath === tab.workspacePath &&
      (sessionId ? t.sessionId === sessionId : launchId && t.launchId === launchId)) ??
      (!sessionId ? tabs.find(t => t.engine === tab.engine && t.workspacePath === tab.workspacePath &&
        t.sessionId === null) : undefined);
  }) : undefined;
  return { current: () => owner, unsubscribe };
}

function beginTurn(
  context: SendContext,
  tab: ActiveSession,
  composerText: string,
  prompt: string,
  images: string[],
  options?: TurnOptions,
  queued?: QueuedMessage,
) {
  const { set, get, pendingSends, computerUseRows } = context;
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
  const hookRunId = newId();
  const selection = resolveSelection(context, tab, key, hookRunId);
  const { model, effort, provider } = selection;
  // Optimistic user message.
  const workspace = workspaceMetadata(get().workspaces, tab.workspacePath);
  const priorRoutes = new Set(routedRunsFor(key));
  // 队列可能在上次 IPC 回执之前启动。替换当前指针不等于用户按下停止。
  if (!tab.sessionId && get().bySession[key]?.interrupted) {
    set((s) => {
      const current = s.bySession[key];
      const detached = detachPendingLaunch(s, key);
      if (!detached.bySession || !current.pendingRunId) return {};
      const detachedKey = `launch:${current.pendingRunId}:${key}`;
      const patch = { ...detached, bySession: {
        ...detached.bySession,
        [detachedKey]: { ...current, queue: [] },
        [key]: { ...EMPTY_SESSION, queue: current.queue },
      } };
      return { ...patch, ...releaseDetachedLaunch({ ...s, ...patch }, detachedKey, current.pendingRunId) };
    });
  }
  // Restore the old draft and queue before the replacement can move this
  // key to a native session. The old hook may still be waiting at that point.
  const previous = [...pendingSends.values()].find(send => send.key === key && send.preparing);
  previous?.withdrawPreparation();
  const pendingSend = { key, cancelled: false, preparing: true, runId: hookRunId, withdrawPreparation };
  pendingSends.set(hookRunId, pendingSend);
  if (!tab.sessionId) {
    set((s) => {
      const owns = (t: ActiveSession) => t.engine === engine && t.sessionId === null && t.workspacePath === tab.workspacePath;
      const openTabs = s.openTabs.map((t) => owns(t) ? { ...t, launchId: hookRunId } : t);
      const active = s.active && owns(s.active) ? { ...s.active, launchId: hookRunId } : s.active;
      persistTabs(openTabs, active);
      return { openTabs, active };
    });
  }
  const pendingLaunchKey = () => !tab.sessionId
    ? Object.keys(get().bySession).find(candidate => {
        const session = get().bySession[candidate];
        return session.pendingRunId === hookRunId || session.activeRunId === hookRunId ||
          session.settledRunIds?.includes(hookRunId);
      }) ?? key
    : key;
  const launchTab = !tab.sessionId ? trackLaunchTab(context, tab, hookRunId) : undefined;
  beginPreparation(key, hookRunId);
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
      interrupted: false,
      turnStartedAt: Date.now(),
      activeModel: model,
      // The launch record: this is what the next send starts from.
      requestedModel: selection.selector ?? null,
      activeRunId: hookRunId,
      ...(!tab.sessionId ? { pendingRunId: hookRunId } : {}),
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
  if (optimisticRow && options?.computerUse) computerUseRows.add(optimisticRow);
  let finished = false;
  function finish(outcome: "accepted" | "rejected" | "cancelled") {
    if (finished) return;
    finished = true;
    launchTab?.unsubscribe?.();
    releaseUnacked();
    pendingSends.delete(hookRunId);
    // The cleanup guard must see that this request no longer awaits an ACK.
    // A cancelled receipt can also have retired a different backend run id.
    const detached = `launch:${hookRunId}:${key}`;
    if (!tab.sessionId && get().bySession[detached]) {
      set(s => releaseDetachedLaunch(s, detached, hookRunId));
    }
    finishPreparation(key, hookRunId, outcome, () => context.events.replayUnclaimedEvents(context.replayDeps));
  }
  function withdrawPreparation() {
    const owner = pendingLaunchKey();
    const restore = owner !== key && launchTab?.current()?.sessionId === null;
    withdrawUnsent(turn, owner, restore ? key : owner);
    set(s => {
      const original = s.bySession[owner];
      if (original?.activeRunId !== hookRunId) return {};
      const bySession = { ...s.bySession, [owner]: {
        ...original, activeRunId: undefined, pendingRunId: undefined, streaming: false, turnStartedAt: null,
      } };
      if (restore && original.queue.length && bySession[key]) {
        bySession[key] = { ...bySession[key], queue: [...original.queue, ...bySession[key].queue] };
        bySession[owner].queue = [];
      }
      return {
        bySession,
        streamingByKey: setSessionFlag(s.streamingByKey, owner, false),
        retryingByKey: setSessionFlag(s.retryingByKey, owner, false),
      };
    });
    pendingSend.cancelled = true;
    finish("cancelled");
  }
  const turn = {
    context, tab, composerText, prompt, images, options,
    engine, key, workspace, hookRunId, priorRoutes, pendingSend, pendingLaunchKey,
    finish, launchTab, optimisticRow, ...selection,
  };
  return turn;
}

export type PreparedTurn = NonNullable<ReturnType<typeof beginTurn>>;

// Only the original row belongs to this request. An automatic reply or a
// newly drained queue item may already follow it when the rejection lands.
function withdrawUnsent(turn: PreparedTurn, target: string, draftKey = target) {
  const { context: { get, set }, pendingSend, optimisticRow, options, composerText, images } = turn;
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
  state.setDraft(draftKey, [composerText, state.drafts[draftKey]].filter(Boolean).join("\n"));
  if (images.length) {
    state.setComposerAttachments(draftKey, mergeAttachments(
      { ...EMPTY_ATTACHMENTS, images }, state.composerAttachments[draftKey] ?? EMPTY_ATTACHMENTS,
    ));
  }
}

function abandonedDuringPreparation(turn: PreparedTurn) {
  const { pendingSend, options } = turn;
  if (!pendingSend.cancelled) return false;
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
    priorTurnSettled: false,
  };
  const settleLaunch = registerPendingRunLifecycle(hookRunId, lifecycle);
  // Refresh independently: a slow history read must not delay sending or Stop.
  void get().refreshSessionUsage(key);
  // Stop and early events must address the same lifecycle registered above.
  const requestedRunId = hookRunId;
  turn.pendingSend.preparing = false;
  void reapOrphanedRuns(set, routeRun(requestedRunId, turn.pendingLaunchKey()));
  if (agentResolveError) {
    patchSession(set, turn.pendingLaunchKey(), { error: agentResolveError });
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

// Only a definitive refusal returns this local row to the same open tab.
// Preserve the replacement's messages, composer, run and channel selection.
function rejectDetached(turn: PreparedTurn, owner: string, error: string, uncertain: boolean) {
  const { context: { set, computerUseRows }, pendingSend, hookRunId, optimisticRow, options } = turn;
  set(s => {
    const source = s.bySession[owner];
    if (source?.pendingRunId !== hookRunId) return {};
    const tab = turn.launchTab?.current();
    const target = tab && sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    const destination = target && s.bySession[target];
    const bySession = { ...s.bySession };
    const cancelled = pendingSend.cancelled;
    const restore = !cancelled && !options?.onStarted && optimisticRow && source.messages.includes(optimisticRow);
    let transferred = false;
    if (restore && target && destination) {
      if (uncertain) {
        bySession[target] = { ...destination, error, deliveryUncertain: true };
      } else {
        const row = { ...optimisticRow, seq: (destination.messages.at(-1)?.seq ?? 0) + 1 };
        if (computerUseRows.has(optimisticRow)) computerUseRows.add(row);
        bySession[target] = {
          ...destination, error, messages: [...destination.messages, row],
          queue: [...source.queue, ...destination.queue],
        };
        transferred = true;
      }
    }
    bySession[owner] = {
      ...source, streaming: false, activeRunId: undefined, turnStartedAt: null,
      pendingRunId: uncertain ? hookRunId : undefined,
      error: transferred || cancelled ? null : error, deliveryUncertain: uncertain,
      ...(transferred && { messages: source.messages.filter(row => row !== optimisticRow), queue: [] }),
    };
    return {
      bySession,
      streamingByKey: setSessionFlag(s.streamingByKey, owner, false),
      retryingByKey: setSessionFlag(s.retryingByKey, owner, false),
    };
  });
}

function rejectTurn(
  turn: PreparedTurn,
  launch: RegisteredLaunch | undefined,
  error: unknown,
): false {
  const { context, pendingSend, hookRunId, key, priorRoutes, options } = turn;
  const { get, set, drainQueue, events: { finishRunLifecycle, dropRunUsage } } = context;
  const reason = error instanceof Error ? error.message : error;
  const conflict = typeof reason === "string" && reason.includes("CCGUI_FOLLOWUP_CHANGED");
  const uncertain = typeof reason === "string" && reason.includes("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
  const recoveryFailed = reason === "CCGUI_CODEX_HISTORY_RECOVERY_FAILED";
  const sendError = uncertain ? i18n.t("chat.followupDeliveryUnknown")
    : conflict ? i18n.t("chat.followupChanged") : errorText(error);
  if (pendingSend.cancelled) finishRunLifecycle(hookRunId, "cancelled");
  else finishRunLifecycle(hookRunId, "failed", sendError);
  launch?.settleLaunch();
  // An authoritative terminal event already completed this turn. Its
  // late transport error must not fail another turn using the same key.
  if (settledRuns.has(hookRunId)) return false;
  const failedKey = runRouting.get(hookRunId) ?? turn.pendingLaunchKey();
  const failedSession = get().bySession[failedKey];
  runRouting.delete(hookRunId);
  untrackRun(hookRunId);
  dropRunUsage(hookRunId);
  if (failedKey === `launch:${hookRunId}:${key}`) {
    rejectDetached(turn, failedKey, sendError, uncertain);
    if (options?.computerUse) releaseComputerUseIfIdle(get());
    if (options?.onStarted) throw error;
    return false;
  }
  // Stop may have retired the route already. A definitive rejection
  // means no native id can arrive for this launch, even on a detached key.
  if (!uncertain && failedSession?.pendingRunId === hookRunId) {
    patchSession(set, failedKey, { pendingRunId: undefined });
  }
  if (!failedSession || failedSession.activeRunId !== hookRunId) {
    if (!uncertain) withdrawUnsent(turn, failedKey);
    if (options?.onStarted) throw error;
    return false;
  }
  const resumed = routedRunsFor(failedKey).some(id => !priorRoutes.has(id));
  // A session event can rekey this run and free the pending key before
  // invoke rejects. Only the owner of that native turn may settle it.
  const ownsSend = !pendingSend.cancelled;
  const priorTurnSettled = launch?.lifecycle.priorTurnSettled;
  if (!uncertain && (!ownsSend || conflict || recoveryFailed || resumed || priorTurnSettled || options?.onStarted)) {
    withdrawUnsent(turn, failedKey);
  }
  if (options?.computerUse && !pendingSend.cancelled) releaseComputerUseIfIdle(get());
  if (ownsSend) {
    if (!resumed) {
      set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, failedKey, false) }));
      patchSession(set, failedKey, {
        error: sendError, deliveryUncertain: uncertain, activeRunId: undefined, streaming: false, turnStartedAt: null,
      });
      // Automatic drains advance after a failed spawn. An explicit Send Now
      // authorizes only the selected item, even if the host rejects it.
      void get().refreshSessionUsage(failedKey);
      if (launch && !options?.sendNow && !uncertain && !recoveryFailed && (!conflict || priorTurnSettled) &&
          !get().bySession[failedKey]?.interrupted) {
        drainQueue(failedKey);
      }
    } else if (uncertain || !options?.onStarted) {
      patchSession(set, failedKey, { error: sendError, deliveryUncertain: uncertain, activeRunId: undefined });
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
  options?: TurnOptions,
  queued?: QueuedMessage,
): Promise<boolean> {
  if (!prompt.trim() && images.length === 0) return false;
  const composerText = prompt;
  // A pinned bot's assembled prompt rides along as a tail block the
  // transcript keeps (the bubble strips it back out for display). Slash
  // prompts ("/compact") never get it, and a re-sent committed message
  // already carries its block, so re-injecting would duplicate it.
  //
  // The block is frozen on first send: the rest of this session reuses that
  // exact text, so editing the bot mid-conversation cannot change a prompt
  // the model has already been primed with (and the prefix cache holds).
  const { get } = context;
  const { selectedBot, memoryBot, memoryToolAvailable } = botSelection(context, tab);
  // Built-in resolve failures are re-flagged after the optimistic-turn
  // patch below (which resets `error` for the new turn).
  let agentResolveError: string | null = null;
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
        const block = builtInBlock(resolved);
        freezeSelectedBotBlock(tab.workspacePath, tab.sessionId, block);
        prompt += `\n\n${block}`;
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
      } else {
        // The bot was deleted between picking and sending. Say so instead
        // of silently sending a bare prompt the user did not ask for.
        clearSelectedBot(tab.workspacePath, tab.sessionId);
        agentResolveError = i18n.t("chat.botUnavailable");
      }
    }
  }
  // Resolving an agent can await IPC. A queued send may use a new picker
  // selection, but must never revive a closed tab or switch launch owners.
  if (queued) {
    const current = get().openTabs.find(t => t.engine === tab.engine && t.workspacePath === tab.workspacePath &&
      t.sessionId === tab.sessionId && t.launchId === tab.launchId);
    if (!current) return false;
    tab = current;
  }
  const turn = beginTurn(context, tab, composerText, prompt, images, options, queued);
  if (!turn) return false;
  const { engine, hookRunId, workspace, pendingSend } = turn;
  let launch: RegisteredLaunch | undefined;
  let outcome: "accepted" | "rejected" | "cancelled" = "rejected";
  try {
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
    launch = registerLaunch(turn, scope, beforeTurn, agentResolveError);
    const result = await startTurn(turn, launch, memoryBot);
    const accepted = acceptLaunch(turn, launch, result, pendingSwitch, switchEvent);
    outcome = pendingSend.cancelled || accepted === "interrupt" ? "cancelled" : "accepted";
    if (accepted === "interrupt") {
      return ipc.interruptSession(result.runId).then(() => false, () => false);
    }
    return accepted;
  } catch (error) {
    return rejectTurn(turn, launch, error);
  } finally {
    turn.finish(pendingSend.cancelled ? "cancelled" : outcome);
  }
}

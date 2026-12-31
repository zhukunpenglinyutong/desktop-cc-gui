import { holdWaitingInput } from "./stream";
import { supportsPersistent } from "../persistent";
import { isPseudoProvider } from "@/features/settings/providers";
import { forgetSessionContributions } from "./session-contributions";
import { rememberSelection } from "./selection-persistence";
import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { newId } from "@/lib/id";
import { originalPrompt } from "./message-order";
import i18n from "@/lib/i18n";
import { sameTab, sessionKey, type ActiveSession } from "./persistence";
import {
  EMPTY_SESSION,
  patchSession,
  resolveLaunchModel,
  resolveSessionEffort,
  resolveSessionProvider,
  routeRun,
  routedRunsFor,
  runRouting,
  settledRuns,
  setSessionFlag,
  stoppingRuns,
  trackUnackedSend,
  untrackRun,
} from "./stream";
import { EMPTY_ATTACHMENTS, mergeAttachments } from "./attachments";
import { releaseComputerUseIfIdle, setComputerUseShortcut } from "./computer-use";
import { computerUseRefusalKey } from "../computer-use";
import type { SendOptions } from "./types";
import { buildBotBlock, hasAgentBlock } from "../components/agent-block";
import { clearSelectedBot, freezeSelectedBotBlock, getSelectedBot } from "@/features/bots/selected-bot";
import { buildBotPromptBlock } from "@/features/bots/bot-block";
import { engineSupportsMemory } from "@/features/bots/memory";
import { botById } from "@/features/bots/bot-store";
import { assembleBotPrompt, builtInBotShell } from "@/features/bots/bot-prompt";
import type { Launch, QueueLaunch, QueueState } from "./message-queue-actions";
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

type PromptOptions = SendOptions & {
  queueLaunch?: QueueLaunch;
  releaseBot?: () => void;
  canResume?: () => boolean;
};
type PendingSend = {
  cancelled: boolean;
  runId: string;
  retryStop?: (runId: string) => Promise<void>;
  restoreUnsent?: () => void;
  release?: () => void;
};

export type SendPrompt = (
  tab: ActiveSession,
  prompt: string,
  images: string[],
  options?: PromptOptions,
) => Promise<boolean>;

export interface SendContext extends Pick<MessagingDeps, "get" | "set"> {
  events: typeof import("./engine-events");
  replayDeps: EngineEventDeps;
  computerUseRows: WeakSet<object>;
  queues: QueueState;
  pendingSends: Map<string, PendingSend>;
  drainQueue: (key: string) => void;
  reserveSession?: (launch: Launch) => string | undefined;
}

async function preparePrompt(
  context: SendContext,
  launch: Launch,
  prompt: string,
  images: string[],
  options?: PromptOptions,
) {
  const { get, set, computerUseRows, pendingSends, queues, drainQueue } = context;
  const { origin, preparing } = queues;
  const { target } = launch;
  const queued = options?.queueLaunch?.item;
  if (!prompt.trim() && images.length === 0) return;
  const composerText = prompt;
  const state = get();
  const reservedKey = options?.onStarted ? context.reserveSession?.(launch) : undefined;
  const pluginNew = reservedKey !== undefined;
  const open = state.openTabs.find(candidate =>
    sameTab(candidate, target.engine, target.sessionId, target.workspacePath));
  const tab = pluginNew ? target : open ?? target;
  const engine = tab.engine;
  const key = reservedKey ?? sessionKey(engine, tab.sessionId, tab.workspacePath);
  const submitted = options?.queueLaunch?.source ?? origin(tab);
  const permission = pluginNew ? "auto" : submitted.permission;
  function fullAccessRevoked() {
    if (engine !== "codex" || permission !== "bypass") return false;
    if (launch.revoked) return true;
    // Storage may be newer than the tab while another window's event is pending.
    const local = get().openTabs.find(candidate => sameTab(candidate, engine, tab.sessionId, tab.workspacePath));
    const current = origin(local ?? tab);
    return current.permission !== "bypass" || current.revision !== submitted.revision;
  }
  const initial = pluginNew ? undefined : state.bySession[key];
  const model = resolveLaunchModel(tab, initial, state.models[engine]) || null;
  const effort = resolveSessionEffort(tab, initial, state.efforts[engine]) ?? null;
  const provider = pluginNew ? resolveSessionProvider(tab, initial, state.providers[engine]) ?? null : submitted.provider ?? null;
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
  options?.releaseBot?.();
  if (launch.discarded || (options?.canResume && !options.canResume())) {
    if (preparing.get(key) === queued) preparing.delete(key);
    if (options?.onStarted) throw new Error("CCGUI_FOLLOWUP_CHANGED");
    return;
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
  const listedSource = tab.sessionId
    ? historyRoute(get(), engine, tab.sessionId, tab.workspacePath)
    : undefined;
  const cached = get().bySession[key];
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
  const queuedLaunch = options?.queueLaunch;
  if (queuedLaunch) {
    if (!queuedLaunch.ready()) return null;
    const rest = get().bySession[key].queue.slice(1);
    patchSession(set, key, {
      queue: cuaRefusal ? [{ ...queuedLaunch.item, blocked: true }, ...rest] : rest,
    });
  }
  if (cuaRefusal) {
    patchSession(set, key, { error: i18n.t(cuaRefusal) });
    return null;
  }
  if (selectedBot && getSelectedBot(tab.workspacePath, tab.sessionId) === selectedBot) {
    if (resolvedBlock) freezeSelectedBotBlock(tab.workspacePath, tab.sessionId, resolvedBlock);
    if (agentResolveError) clearSelectedBot(tab.workspacePath, tab.sessionId);
  }
  // Optimistic user message.
  const workspace = workspaceMetadata(get().workspaces, tab.workspacePath);
  const priorRoutes = new Set(routedRunsFor(key));
  const hookRunId = newId();
  const pendingSend: PendingSend = { cancelled: false, runId: hookRunId };
  pendingSends.set(key, pendingSend);
  const releaseUnacked = trackUnackedSend(key, hookRunId);
  let codexSteer = engine === "codex" && effort === "persistent" &&
    !options?.onStarted && !options?.nativeCompact && !options?.computerUse
    ? { ...submitted, runId: hookRunId, model, provider } : undefined;
  launch.cancel = () => {
    if (pendingSends.get(key) !== pendingSend) return;
    pendingSend.cancelled = true;
    pendingSends.delete(key);
    releaseUnacked();
    if (get().bySession[key]) {
      const activity = remainingActivity(key);
      set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, key, activity.streaming) }));
      patchSession(set, key, { ...activity, activeComputerUse: false, computerUseRunId: undefined });
    }
  };
  if (engine === "codex" && effort === "persistent") {
    // Until validation succeeds the prompt has neither a transcript row nor a run.
    pendingSend.release = releaseUnacked;
    pendingSend.restoreUnsent = () => {
      if (options?.onStarted || options?.nativeCompact || options?.canResume) return;
      const current = get();
      const queue = current.bySession[key]?.queue ?? [];
      const channelChanged = origin(current.openTabs.find(t =>
        sameTab(t, engine, tab.sessionId, tab.workspacePath)) ?? tab).provider !== submitted.provider;
      if (queued || (channelChanged && (options?.computerUse || !tab.sessionId)) || queue.length || current.drafts[key] || current.composerAttachments[key]?.images.length) {
        const head = queued ?? {
          id: newId(), text: composerText, source: submitted, images, queuedAt: Date.now(),
          computerUse: options?.computerUse === true,
        };
        const restored = pendingSend.cancelled || remainingActivity(key).streaming ||
          fullAccessRevoked() || !queues.sourceTab(key, submitted)
          ? { ...head, source: submitted, manualOnly: true } : head;
        patchSession(set, key, { queue: [restored, ...queue] });
      } else {
        const text = composerText;
        current.setDraft(key, text);
        patchSession(set, key, {
          recoveredInput: { source: submitted, text, images, computerUse: options?.computerUse === true },
          retryComposer: true,
        });
        if (images.length) current.setComposerAttachments(key, { images, previews: {}, error: null });
      }
    };
    // Keep Stop available without committing a message or starting plugin hooks.
    set(s => ({
      streamingByKey: setSessionFlag(s.streamingByKey, key, true),
      bySession: {
        ...s.bySession,
        [key]: { ...(s.bySession[key] ?? EMPTY_SESSION), streaming: true, interrupted: false, error: null, codexSteer },
      },
    }));
    let failure: string | null = null;
    try {
      const catalog = await ipc.listEngineModels(engine, tab.workspacePath, true);
      if (catalog.remote) codexSteer = undefined;
      if (!catalog.authoritative) {
        failure = i18n.t("chat.effortCatalogFailed", { reason: "" });
      } else if (!model || !supportsPersistent(catalog.supportedReasoningEfforts, model)) {
        failure = i18n.t("chat.effortPersistentUnavailable");
      } else if (!pendingSend.cancelled && provider && !isPseudoProvider(provider)) {
        const configured = (await ipc.getCliConfig())?.codex?.providers;
        if (configured && !hasProvider(configured, provider)) failure = i18n.t("chat.queueProviderMissing");
      }
    } catch (error) {
      failure = i18n.t("chat.effortCatalogFailed", { reason: errorText(error) });
    }
    if (launch.discarded && options?.onStarted) throw new Error("CCGUI_FOLLOWUP_CHANGED");
    if (pauseInvalidQueue(context, key, pendingSend, releaseUnacked, options?.queueLaunch)) return;
    if (fullAccessRevoked()) failure = i18n.t("chat.fullAccessRevoked");
    if (pendingSend.cancelled || failure) {
      releaseUnacked();
      if (pendingSends.get(key) === pendingSend) pendingSends.delete(key);
    }
    if (pendingSend.cancelled) return;
    if (failure) {
      set(s => {
        const current = s.bySession[key] ?? EMPTY_SESSION;
        const activity = remainingActivity(key);
        return {
          streamingByKey: setSessionFlag(s.streamingByKey, key, activity.streaming),
          bySession: {
            ...s.bySession,
            [key]: {
              ...current, ...holdWaitingInput(current), ...activity, error: failure,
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
  // Optimistic user message, right away: the hooks below can take up to
  // their timeout, and the turn must be visible (and stoppable) meanwhile.
  set((s) => ({
    streamingByKey: setSessionFlag(s.streamingByKey, key, true),
  }));
  // A second turn can start before the scanner replaces the optimistic row.
  // Keep the original registration until we see a real transcript.
  const timeline = get().bySession[key];
  const currentTab = pluginNew ? tab : get().openTabs.find(candidate =>
    sameTab(candidate, engine, tab.sessionId, tab.workspacePath)) ?? tab;
  const currentProvider = resolveSessionProvider(currentTab, timeline, get().providers[engine]) ?? null;
  if (tab.sessionId) {
    const selected = resolveSessionEffort(currentTab, timeline, get().efforts[engine]) ?? effort;
    rememberSelection(engine, tab.sessionId, { model, effort: selected, provider: currentProvider });
  }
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
  const localPrompt = { requestId: hookRunId };
  appendCommittedRows(
    set,
    key,
    [
      {
        localPrompt,
        role: "user",
        text: prompt,
        ts: new Date().toISOString(),
        images: images.length ? [...images] : undefined,
      },
    ],
    {
      streaming: true,
      historySource,
      observedTurn: undefined,
      ...(!codexSteer && holdWaitingInput(timeline)),
      codexSteer: codexSteer && timeline?.codexSteer?.runId === hookRunId ? timeline.codexSteer : codexSteer,
      closedDraft: timeline?.streaming ? timeline.closedDraft : undefined,
      error: null,
      codexProviderConflict: undefined,
      deliveryUncertain: false,
      retryComposer: false,
      ...(!options?.queueLaunch && !options?.onStarted && !options?.nativeCompact && { recoveredInput: undefined }),
      interrupted: false,
      turnStartedAt: Date.now(),
      activeModel: model,
      // The launch record: this is what the next send starts from.
      requestedModel: model,
      activeEffort: effort,
      activeProvider: currentProvider,
      // Only the current local launch owns the stop shortcut.
      activeComputerUse: options?.computerUse === true,
      computerUseRunId: options?.computerUse ? hookRunId : undefined,
      // The tail indicator counts this reply, not the one before it.
      turnUsage: null,
      nextEffort: nextEffort === effort ? undefined : nextEffort,
      // The check belongs to this run: the launch event reopens it.
      responseCheck: null,
    },
  );
  const optimisticRow = get().bySession[key]?.messages.at(-1);
  context.queues.origins.set(localPrompt, submitted);
  if (optimisticRow && !options?.onStarted && !options?.nativeCompact && !options?.canResume) {
    const pending: PendingSend = pendingSend;
    pending.release = releaseUnacked;
    pending.restoreUnsent = () => {
      const session = get().bySession[key];
      if (!session?.messages.some(row => row.localPrompt === localPrompt)) return;
      const item = options?.queueLaunch?.item ?? {
        id: newId(), text: composerText, source: submitted, images, queuedAt: Date.now(),
        computerUse: options?.computerUse === true,
      };
      patchSession(set, key, {
        messages: session.messages.filter(row => originalPrompt(row) !== optimisticRow),
        activeComputerUse: false, computerUseRunId: undefined,
        queue: [{ ...item, manualOnly: true }, ...session.queue],
      });
    };
  }

  if (optimisticRow && options?.computerUse) computerUseRows.add(optimisticRow);
  return {
    context, key, tab, engine, hookRunId, workspace, prompt, images, options, model, effort, provider,
    pendingSend, releaseUnacked, priorRoutes, optimisticRow, composerText, pluginNew, permission,
    agentResolveError, memoryBot: memoryToolAvailable ? pinnedBot.id : null, fullAccessRevoked, submitted,
  };
}

export type PreparedTurn = NonNullable<Awaited<ReturnType<typeof preparePrompt>>>;

// Only the original row belongs to this request. An automatic reply or a
// newly drained queue item may already follow it when the rejection lands.
function withdrawUnsent(turn: PreparedTurn, target: string) {
  const { context: { get, set }, pendingSend, hookRunId, options, composerText, images } = turn;
  if (pendingSend.cancelled) return;
  const state = get();
  const session = state.bySession[target];
  const optimisticRow = session?.messages.find(row => originalPrompt(row) === turn.optimisticRow);
  if (!optimisticRow && !session?.messages.some(row => row.localPrompt?.requestId === hookRunId)) return;
  patchSession(set, target, {
    messages: session.messages.filter(row => row !== optimisticRow),
    ...((session.computerUseRunId === pendingSend.runId || (!session.computerUseRunId &&
        session.messages.findLast(row => row.role === "user") === optimisticRow)) && {
      activeComputerUse: false, computerUseRunId: undefined,
    }),
  });
  if (options?.onStarted || options?.canResume || options?.nativeCompact) return; // Host prompts never belong to the composer.
  if (turn.engine === "codex" && (state.drafts[target] || state.composerAttachments[target]?.images.length ||
      turn.context.queues.origin(turn.tab).provider !== turn.submitted.provider)) {
    patchSession(set, target, { queue: [{
      id: newId(), text: composerText, images, queuedAt: Date.now(), source: turn.submitted,
      manualOnly: true, computerUse: options?.computerUse === true,
    }, ...session.queue] });
    return;
  }
  const recovery = turn.engine === "codex" || options?.queueLaunch
    ? { text: composerText, images, source: turn.submitted, computerUse: options?.computerUse === true }
    : undefined;
  set(current => ({
    drafts: { ...current.drafts, [target]: [composerText, current.drafts[target]].filter(Boolean).join("\n") },
    ...(images.length && { composerAttachments: {
      ...current.composerAttachments,
      [target]: mergeAttachments({ ...EMPTY_ATTACHMENTS, images }, current.composerAttachments[target] ?? EMPTY_ATTACHMENTS),
    } }),
    ...(recovery && { bySession: {
      ...current.bySession, [target]: { ...current.bySession[target], recoveredInput: recovery },
    } }),
  }));
}

/** Only clear the turn clock when the cancelled launch was the last owner. */
function remainingActivity(key: string) {
  return routedRunsFor(key).some(id => !stoppingRuns.has(id))
    ? { streaming: true }
    : { streaming: false, turnStartedAt: null, compaction: null };
}

// A removed tab may already have reopened with the same id and permission.
// Once the original selection is lost, only a manual send can resume it.
function pauseInvalidQueue(
  { set, pendingSends }: SendContext, key: string, pendingSend: PendingSend,
  releaseUnacked: () => void, queueLaunch?: QueueLaunch, optimisticRow?: object,
) {
  if (!queueLaunch || pendingSend.cancelled || pendingSends.get(key) !== pendingSend ||
      queueLaunch.check()) return false;
  pendingSends.delete(key);
  releaseUnacked();
  set(s => {
    const current = s.bySession[key];
    if (!current) return {};
    const head = { ...queueLaunch.item, source: queueLaunch.source, manualOnly: true };
    const activity = remainingActivity(key);
    return {
      streamingByKey: setSessionFlag(s.streamingByKey, key, activity.streaming),
      bySession: {
        ...s.bySession,
        [key]: {
          ...current, ...activity, error: i18n.t("chat.queuePaused"),
          queue: [head, ...current.queue],
          ...(optimisticRow && {
            messages: current.messages.filter(row => originalPrompt(row) !== optimisticRow),
            activeComputerUse: false, computerUseRunId: undefined,
          }),
        },
      },
    };
  });
  return true;
}

function abandonedDuringPreparation(turn: PreparedTurn) {
  if (pauseInvalidQueue(turn.context, turn.key, turn.pendingSend, turn.releaseUnacked,
      turn.options?.queueLaunch, turn.optimisticRow)) return true;
  const { context: { pendingSends }, pendingSend, key, releaseUnacked, options } = turn;
  if (!pendingSend.cancelled && pendingSends.get(key) === pendingSend) {
    if (!turn.fullAccessRevoked() && (!options?.canResume || options.canResume())) return false;
    pendingSends.delete(key);
    const { set } = turn.context;
    const activity = remainingActivity(key);
    set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, key, activity.streaming) }));
    patchSession(set, key, {
      ...activity,
      error: options?.canResume ? null : i18n.t("chat.fullAccessRevoked"),
    });
  }
  releaseUnacked();
  withdrawUnsent(turn, key);
  if (options?.onStarted) throw new Error("CCGUI_FOLLOWUP_CHANGED");
  return true;
}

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

function hasProvider(providers: object, id: string) {
  if (Object.hasOwn(providers, id)) return true;
  return Object.keys(providers).filter(key => key.endsWith("_" + id) || id.endsWith("_" + key)).length === 1;
}

export function reservePluginSession(context: SendContext, launch: Launch) {
  const tab = launch.target;
  if (tab.sessionId !== null || tab.engine !== "codex") return;
  const key = "plugin:" + newId();
  launch.cleanup = () => {
    if (!routedRunsFor(key).length) clearPluginLaunch(context, key, tab);
  };
  return key;
}

function clearPluginLaunch(context: SendContext, key: string, tab: ActiveSession) {
  context.set(state => {
    const bySession = { ...state.bySession };
    delete bySession[key];
    return {
      bySession,
      streamingByKey: setSessionFlag(state.streamingByKey, key, false),
      sessionContributions: forgetSessionContributions(
        state.sessionContributions, tab.engine, key, tab.workspacePath,
      ) ?? state.sessionContributions,
    };
  });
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
    releaseTemporary: turn.pluginNew ? () => clearPluginLaunch(turn.context, key, tab) : undefined,
    codexInput: engine === "codex" && tab.sessionId && turn.optimisticRow &&
      !options?.nativeCompact && !options?.onStarted && !options?.canResume &&
      !hasAgentBlock(turn.composerText) && !isResumeNudgeRow(turn.optimisticRow)
      ? { row: turn.optimisticRow, text: turn.composerText, images: turn.images, source: turn.submitted } : undefined,
    engine,
    computerUse: options?.computerUse === true,
    sessionId: tab.sessionId,
    workspace,
    captures: beforeTurn.internalMessageCaptures.filter(isInternalMessageCaptureActive),
    initialSelection: tab.sessionId ? undefined : {
      model: turn.model, effort: turn.effort, provider: turn.provider,
    },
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
  const { tab, hookRunId, engine, workspace, prompt, images, options, model, effort, provider } = turn;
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
    permission: turn.permission,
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
  if (!uncertain && (!ownsSend || conflict || recoveryFailed || resumed || lifecycle.priorTurnSettled || options?.onStarted)) {
    withdrawUnsent(turn, failedKey);
  }
  untrackRun(hookRunId);
  dropRunUsage(hookRunId);
  if (options?.computerUse && !pendingSend.cancelled) releaseComputerUseIfIdle(get());
  if (ownsSend) {
    if (!resumed) {
      const failed = get().bySession[failedKey];
      if (failed?.codexSteer?.waiting?.length) patchSession(set, failedKey, holdWaitingInput(failed));
      set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, failedKey, false) }));
      patchSession(set, failedKey, {
        error: sendError, deliveryUncertain: uncertain, streaming: false, turnStartedAt: null,
        retryComposer: recoveryFailed || conflict,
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

export async function sendPrompt(
  context: SendContext,
  target: ActiveSession,
  prompt: string,
  images: string[],
  options?: PromptOptions,
): Promise<boolean> {
  const attempt: Launch = { target, discarded: false };
  const { launches } = context.queues;
  launches.add(attempt);
  try {
    const turn = await preparePrompt(context, attempt, prompt, images, options);
    if (!turn) return false;
    return await dispatchPrompt(turn, attempt);
  } finally {
    launches.delete(attempt);
    attempt.cleanup?.();
  }
}

async function dispatchPrompt(turn: PreparedTurn, attempt: Launch) {
  const { context: { get, pendingSends, events, replayDeps, queues }, agentResolveError, tab, memoryBot } = turn;
  const { key, engine, hookRunId, workspace, pendingSend, releaseUnacked } = turn;
  const pendingSwitch = turn.pluginNew ? null : get().pendingRuntimeSwitch;
  const switchEvent = switchForTurn(turn, pendingSwitch);
  if (switchEvent) {
    await runBeforeSwitch(switchEvent);
    if (abandonedDuringPreparation(turn)) return false;
  }
  const scope = sessionContributionScope(engine, turn.pluginNew ? key : tab.sessionId, tab.workspacePath);
  const beforeTurn = await collectBeforeTurnContributions({
    runId: hookRunId,
    turnId: hookRunId,
    engine,
    sessionId: tab.sessionId,
    workspace,
    occurredAt: new Date().toISOString(),
  });
  if (abandonedDuringPreparation(turn)) return false;
  queues.launches.delete(attempt);
  const launch = registerLaunch(turn, scope, beforeTurn, agentResolveError);
  try {
    const result = await startTurn(turn, launch, memoryBot);
    const accepted = acceptLaunch(turn, launch, result, pendingSwitch, switchEvent);
    if (accepted === "interrupt") {
      await ipc.interruptSession(result.runId).catch(() => false);
      return false;
    }
    if (pendingSend.retryStop && runRouting.has(result.runId)) {
      if (pendingSends.get(key) === pendingSend) pendingSends.delete(key);
      await pendingSend.retryStop(result.runId);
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

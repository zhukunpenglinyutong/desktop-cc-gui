import i18n from "@/lib/i18n";
import { newId } from "@/lib/id";
import { ipc, type Message } from "@/lib/ipc";
import { isWeb } from "@/lib/platform";
import type { StoreGet, StoreSet, StoreSubscribe } from "./context";
import { effectivePermission, permissionRevision, tabPermission } from "./permissions";
import type { ActiveSession } from "./persistence";
import {
  applyPendingStream,
  drainPending,
  patchSession,
  resolveLaunchModel,
  resolveSessionEffort,
  resolveSessionProvider,
  routedRunsFor,
  type QueuedMessage,
  type SessionState,
  type SetFn,
  stoppingRuns,
} from "./stream";
import type { ChatStore } from "./types";
import { startsUserTurn } from "../internal-rows";
import { runLifecycles } from "./engine-lifecycle";
import { insertAt } from "./message-order";

/** Steering inherits the live turn's settings. A changed selection needs a new turn. */
function matchingOwner(state: ChatStore, key: string, tab: ActiveSession | null, text: string) {
  const session = state.bySession[key];
  const owner = session?.codexSteer;
  if (!owner || tab?.engine !== "codex" || isWeb ||
      !session.streaming || session.interrupted || session.deliveryUncertain || session.compaction ||
      owner.workspacePath !== tab.workspacePath || stoppingRuns.has(owner.runId) ||
      text.trimStart().startsWith("/")) return null;
  if ((owner.revision !== undefined && owner.revision !== permissionRevision(tab)) ||
      effectivePermission(state.engines, "codex", tabPermission("codex", tab, state.permission)) !== owner.permission ||
      resolveSessionEffort(tab, session, state.efforts.codex) !== "persistent" ||
      (resolveLaunchModel(tab, session, state.models.codex) ?? null) !== owner.model ||
      (resolveSessionProvider(tab, session, state.providers.codex) ?? null) !== owner.provider) return null;
  return owner;
}

export function startingSteer(state: ChatStore, key: string, tab: ActiveSession, text: string) {
  const owner = matchingOwner(state, key, tab, text);
  return owner && !owner.turnId ? owner : null;
}

/** Startup input has its own cancel control while the turn is opening. */
export function waitingSteers(session: SessionState | undefined) {
  return session?.streaming ? session.codexSteer?.waiting : undefined;
}

export function steerTarget(state: ChatStore, key: string, tab: ActiveSession | null, text: string) {
  const owner = matchingOwner(state, key, tab, text);
  if (!owner?.turnId || !tab?.sessionId) return null;
  const runs = routedRunsFor(key);
  if (runs.length !== 1 || runs[0] !== owner.runId) return null;
  return {
    runId: owner.runId, sessionId: tab.sessionId, turnId: owner.turnId,
    workspacePath: owner.workspacePath, permission: owner.permission,
  };
}

type Target = NonNullable<ReturnType<typeof steerTarget>>;

/** An edit, removal, or permission change replaces the queued object. */
export function confirmSteer(set: SetFn<ChatStore>, get: StoreGet, key: string, turnId: string, sessionId: string) {
  const { codexSteer, queue } = get().bySession[key];
  if (!codexSteer || codexSteer.turnId) return;
  const { waiting, ...owner } = codexSteer;
  patchSession(set, key, { codexSteer: { ...owner, turnId } });
  if (!waiting?.length) return;
  for (const item of queue) {
    if (!waiting.includes(item) || item.blocked) continue;
    const state = get();
    const session = state.bySession[key];
    if (session?.codexSteer?.runId !== owner.runId || !session.queue.includes(item)) continue;
    const tab = state.openTabs.find(t => t.engine === "codex" &&
      t.sessionId === sessionId && t.workspacePath === owner.workspacePath);
    const valid = tab && (item.source?.revision === undefined || item.source.revision === permissionRevision(tab));
    if (valid && state.trySteer(item.text, item.images, tab)) {
      const current = get().bySession[key];
      if (current?.queue.includes(item)) patchSession(set, key, { queue: current.queue.filter(entry => entry !== item) });
    } else {
      patchSession(set, key, { queue: session.queue.map(entry => entry === item ? { ...entry, manualOnly: true } : entry) });
    }
  }
}

interface Delivery {
  set: StoreSet;
  get: StoreGet;
  key: string;
  target: Target;
  source: NonNullable<QueuedMessage["source"]>;
  canRestoreDraft: () => boolean;
  canSend: () => boolean;
  subscribe: StoreSubscribe;
  dispatches: Map<string, Promise<void>>;
  drainQueue: (key: string) => void;
}

export function appendSteer(delivery: Delivery, text: string, images: string[]) {
  const { key, set, get } = delivery;
  const session = get().bySession[key];
  const messages = applyPendingStream(session, drainPending(key)).slice();
  // Another client may have finished a later request while this one is running.
  const request = runLifecycles.get(delivery.target.runId)?.turnId ?? delivery.target.runId;
  const prompt = messages.findLastIndex(message => message.localPrompt?.requestId === request);
  let index = prompt < 0 ? messages.length : prompt + 1;
  while (index < messages.length && !startsUserTurn(messages[index])) index++;
  const steerId = newId();
  const row = {
    seq: (messages[index - 1]?.seq ?? 0) + 1,
    role: "user", text, images: images.length ? [...images] : undefined,
    ts: new Date().toISOString(), steerId, localPrompt: { requestId: steerId },
  };
  insertAt(messages, index, row);
  patchSession(set, key, {
    messages,
    pendingSteers: [...(session.pendingSteers ?? []), row.steerId],
  });
  // The first submission starts immediately. Only its own run waits for its receipt.
  const { dispatches, target } = delivery;
  const previous = dispatches.get(target.runId);
  let valid = true;
  const unsubscribe = previous && delivery.subscribe(() => {
    if (valid && !delivery.canSend()) valid = false;
  });
  const submit = () => {
    unsubscribe?.();
    return deliverSteer(delivery, row, valid);
  };
  const current = previous ? previous.then(submit, submit) : submit();
  dispatches.set(target.runId, current);
  const release = () => {
    if (dispatches.get(target.runId) === current) dispatches.delete(target.runId);
  };
  void current.then(release, release);
  return row;
}

async function deliverSteer(
  { set, get, key, target, canRestoreDraft, canSend, drainQueue, source }: Delivery,
  row: Message & { steerId: string },
  valid: boolean,
) {
  if (!get().bySession[key]?.pendingSteers?.includes(row.steerId)) return;
  const images = row.images ?? [];
  let result: Awaited<ReturnType<typeof ipc.steerCodexTurn>> | "held" = "held";
  if (valid && canSend()) {
    try {
      result = await ipc.steerCodexTurn({ ...target, prompt: row.text, imagePaths: images });
    } catch {
      result = "uncertain";
    }
  }
  const state = get();
  const session = state.bySession[key];
  // History may be reloaded while an acknowledgement is in flight. Deletion
  // retires the request even if another tab later reuses the session id.
  if (!session?.pendingSteers?.includes(row.steerId)) return;
  const pendingSteers = session.pendingSteers.filter(id => id !== row.steerId);
  const sameTurn = session.codexSteer?.runId === target.runId;
  const resumeQueue = result !== "uncertain" && !session.deliveryUncertain &&
    !pendingSteers.length && !session.streaming && !session.interrupted && session.queue.length > 0;
  if (result === "accepted" || result === "uncertain") {
    const boundary = session.messages.findIndex(message => message.steerId === row.steerId);
    const uncertain = result === "uncertain";
    const messages = session.messages.map((message, index) => {
      if (uncertain && index === boundary) return { ...message, steerUncertain: true };
      return sameTurn && index < boundary && message.live ? { ...message, live: false } : message;
    });
    patchSession(set, key, {
      pendingSteers, messages,
      ...(uncertain && (sameTurn || boundary < 0) &&
        { deliveryUncertain: true, error: i18n.t("chat.steerUncertain") }),
    });
    if (resumeQueue) drainQueue(key);
    return;
  }
  const restoreDraft = sameTurn && canRestoreDraft() && !state.drafts[key] &&
    !state.composerAttachments[key]?.images.length;
  patchSession(set, key, {
    pendingSteers,
    messages: session.messages.filter(message => message.steerId !== row.steerId),
    ...(sameTurn && !session.deliveryUncertain && !session.error && { error: i18n.t("chat.steerRejected") }),
    ...(sameTurn && result === "unavailable" && { codexSteer: undefined }),
    ...(!restoreDraft && { queue: [{
      id: newId(), text: row.text, images, queuedAt: Date.now(), manualOnly: true,
      source,
    }, ...session.queue] }),
  });
  if (restoreDraft) {
    state.setDraft(key, row.text);
    if (images.length) state.setComposerAttachments(key, { images, previews: {}, error: null });
    patchSession(set, key, { recoveredInput: { text: row.text, images, source, computerUse: false } });
    if (resumeQueue) drainQueue(key);
  }
}

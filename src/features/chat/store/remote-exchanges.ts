import type { Message } from "@/lib/ipc";
import { startsUserTurn } from "../internal-rows";
import { runLifecycles } from "./engine-lifecycle";
import type { ChatStore } from "./types";
import type { ChatEngineEvent, EngineEventDeps } from "./engine-events";
import { mergeInitialHistory } from "./remote-history";
import { resequenceAfter } from "./message-order";
import {
  applyPendingStream, drainPending, EMPTY_SESSION, observedRuns, patchSession,
  preparingRun, rememberSettledRun, runRouting, type SessionState, settledRuns, stoppingRuns,
} from "./stream";

export function linkOverlappingRuns(
  runId: string, key: string, previous: SessionState | undefined, live: Message[],
) {
  let overlapping = false;
  const preparing = preparingRun(key);
  if (preparing && preparing !== runId && previous?.streaming) {
    const localRow = live.findLast(row => row.localPrompt?.requestId === preparing);
    if (localRow && !observedRuns.has(preparing)) {
      observedRuns.set(preparing, {
        request: preparing, localRow, startedAt: previous.turnStartedAt ?? Date.now(),
        model: previous.activeModel, effort: previous.activeEffort, responseCheck: previous.responseCheck, overlapping: true,
      });
    }
    overlapping = observedRuns.has(preparing);
  }
  for (const [id, route] of runRouting) {
    if (id === runId || route !== key || stoppingRuns.has(id)) continue;
    const sibling = observedRuns.get(id);
    if (sibling) {
      if (!sibling.overlapping) {
        sibling.model = previous?.activeModel;
        sibling.effort = previous?.activeEffort;
        sibling.responseCheck = previous?.responseCheck;
      }
      sibling.overlapping = true;
    } else {
      // An optimistic desktop row can be present before the remote echo.
      const local = runLifecycles.get(id);
      if (!local || !previous?.streaming) continue;
      const localRow = live.findLast(row => row.localPrompt?.requestId === local.turnId) ?? local.codexInput?.row;
      if (!localRow) continue;
      observedRuns.set(id, {
        request: local.turnId, localRow, turn: previous.observedTurn,
        model: previous.activeModel, effort: previous.activeEffort, responseCheck: previous.responseCheck,
        startedAt: previous.turnStartedAt ?? Date.now(), overlapping: true,
      });
    }
    overlapping = true;
  }
  return overlapping;
}

export function exchangeRange(rows: Message[], request: string, localRow?: Message) {
  const start = rows.findIndex(row =>
    startsUserTurn(row) && (row === localRow || row.localPrompt?.requestId === request || row.remoteRequestId === request));
  if (start < 0) return;
  let end = start + 1;
  while (end < rows.length && !startsUserTurn(rows[end])) end++;
  return { start, end };
}

function appendRows(prefix: Message[], suffix: Message[]) {
  for (const row of suffix) {
    prefix.push(resequenceAfter(row, prefix.at(-1)?.seq ?? 0));
  }
  return prefix;
}

/** Keep the existing stream and tool handlers scoped to their own user row
 * when two clients submit to one conversation before either reply finishes. */
export function withObservedExchange(
  event: ChatEngineEvent, key: string, deps: EngineEventDeps,
  deliver: (view: EngineEventDeps) => void,
) {
  const owner = observedRuns.get(event.runId);
  if (!owner) return deliver(deps);
  const session = deps.get().bySession[key];
  if (!session) return;
  if (!owner.overlapping) {
    const lastPrompt = session.messages.findLast(startsUserTurn);
    if (!lastPrompt || lastPrompt === owner.localRow || lastPrompt.remoteRequestId === owner.request) return deliver(deps);
  }
  let range = exchangeRange(session.messages, owner.request, owner.localRow);
  if (!owner.overlapping && (!range || range.end === session.messages.length)) return deliver(deps);
  // A paged transcript can begin inside the oldest visible exchange.
  if (!range) {
    const next = session.messages.findIndex(startsUserTurn);
    range = { start: 0, end: next < 0 ? session.messages.length : next };
  }
  const { turn, startedAt } = owner;
  const { start } = range;
  let end = range.end;
  // Only the synchronous delivery sees a slice. Scheduled frame callbacks
  // and later history refreshes must see the entire conversation.
  let active = true;
  function project(state: ChatStore) {
    const current = state.bySession[key];
    return {
      ...state,
      bySession: { ...state.bySession, [key]: {
        ...current, observedTurn: turn, turnStartedAt: startedAt,
        activeModel: owner?.model ?? current.activeModel,
        activeEffort: owner?.effort ?? current.activeEffort,
        responseCheck: owner?.responseCheck ?? null,
        messages: current.messages.slice(start, end),
      } },
    };
  }
  const view: EngineEventDeps = {
    ...deps,
    allRows: () => deps.get().bySession[key]?.messages ?? [],
    get: () => active ? project(deps.get()) : deps.get(),
    set: update => {
      if (!active) return deps.set(update);
      deps.set(state => {
        const local = project(state);
        const patch = update(local);
        if (patch === local) return state;
        const next = patch.bySession?.[key];
        if (!next) return patch;
        const original = state.bySession[key];
        const earlier = end < original.messages.length;
        owner.model = next.activeModel;
        owner.effort = next.activeEffort;
        owner.responseCheck = next.responseCheck;
        const messages = next.messages === local.bySession[key].messages
          ? original.messages
          : appendRows([...original.messages.slice(0, start), ...next.messages], original.messages.slice(end));
        end = start + next.messages.length;
        return {
          ...patch,
          bySession: { ...patch.bySession, [key]: {
            ...next, messages,
            ...(earlier && {
              activeModel: original.activeModel, activeEffort: original.activeEffort,
              responseCheck: original.responseCheck,
            }),
            ...(next.streaming && { observedTurn: original.observedTurn, turnStartedAt: original.turnStartedAt }),
          } },
        };
      });
    },
  };
  try {
    deliver(view);
    // A shared per-session frame buffer must never carry one request's text
    // into a sibling's tool, terminal, or next display frame.
    const pending = drainPending(key);
    if (pending) patchSession(view.set, key, {
      messages: applyPendingStream(view.get().bySession[key], pending),
    });
  } finally {
    active = false;
  }
}

/** A native session correction may arrive after the remote bridge released
 * its request metadata. Transfer only the completed exchange and its receipt. */
export function moveCompletedExchange(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const terminal = settledRuns.get(event.runId);
  const receipt = terminal?.observed;
  if (!terminal || !receipt || !event.sessionId || receipt.key === key || event.seq < receipt.seq ||
      runRouting.has(event.runId) || event.remoteRequestId !== receipt.request) return;
  const state = deps.get();
  const from = receipt.key;
  const source = state.bySession[from];
  if (!source || state.archivedSessionKeys[key]) return;
  const range = exchangeRange(source.messages, receipt.request);
  if (!range) return;
  const { start, end } = range;
  const turn = source.messages.slice(start, end);
  const target = state.bySession[key];
  const existing = target?.messages ?? [];
  const index = target?.streaming ? existing.findLastIndex(startsUserTurn) : -1;
  const history = index < 0 ? existing : existing.slice(0, index);
  const merged = mergeInitialHistory(history, turn, false);
  const messages = index < 0 ? merged : appendRows(merged, existing.slice(index));
  terminal.sessionId = event.sessionId;
  terminal.observed = { ...receipt, key, seq: event.seq };
  deps.set(current => ({
    bySession: {
      ...current.bySession,
      [from]: {
        ...source, messages: [...source.messages.slice(0, start), ...source.messages.slice(end)],
        settledRunIds: source.settledRunIds?.filter(id => id !== event.runId),
      },
      [key]: {
        ...(target ?? EMPTY_SESSION), messages,
        historyLoaded: target?.historyLoaded ?? Boolean(existing.length),
        settledRunIds: rememberSettledRun(target, event.runId),
      },
    },
  }));
  return turn[0].text;
}

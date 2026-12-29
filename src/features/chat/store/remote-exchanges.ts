import type { Message } from "@/lib/ipc";
import { runLifecycles } from "./engine-lifecycle";
import type { ChatStore } from "./types";
import type { ChatEngineEvent, EngineEventDeps } from "./engine-events";
import { mergeInitialHistory, resequenceAfter, transcriptRows } from "./remote-history";
import {
  applyPendingStream, drainPending, EMPTY_SESSION, observedRuns, patchSession,
  rememberSettledRun, runRouting, type SessionState, settledRuns, stoppingRuns,
} from "./stream";

export function linkOverlappingRuns(
  runId: string, key: string, previous: SessionState | undefined, live: Message[],
) {
  let overlapping = false;
  for (const [id, route] of runRouting) {
    if (id === runId || route !== key || stoppingRuns.has(id)) continue;
    const sibling = observedRuns.get(id);
    if (sibling) {
      sibling.overlapping = true;
    } else {
      // An optimistic desktop row can be present before the remote echo.
      const local = runLifecycles.get(id);
      if (!local || !previous?.streaming) continue;
      let index = live.length - 1;
      while (index >= 0 && live[index].role !== "user") index--;
      const localRow = local.codexInput?.row ?? live[index];
      if (!localRow) continue;
      observedRuns.set(id, {
        request: local.turnId, localRow, turn: previous.observedTurn,
        startedAt: previous.turnStartedAt ?? Date.now(), overlapping: true,
      });
    }
    overlapping = true;
  }
  return overlapping;
}

export function exchangeRange(rows: Message[], request: string, localRow?: Message) {
  const start = rows.findIndex(row =>
    row.role === "user" && (row === localRow || row.remoteRequestId === request));
  if (start < 0) return;
  let end = start + 1;
  while (end < rows.length && rows[end].role !== "user") end++;
  return { start, end };
}

function appendRows(prefix: Message[], suffix: Message[]) {
  for (const row of suffix) {
    const next = resequenceAfter(row, prefix.at(-1)?.seq ?? 0);
    if (next !== row && transcriptRows.has(row)) transcriptRows.add(next);
    prefix.push(next);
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
  if (!owner?.overlapping) return deliver(deps);
  const session = deps.get().bySession[key];
  if (!session) return;
  const range = exchangeRange(session.messages, owner.request, owner.localRow);
  if (!range) return;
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
        messages: current.messages.slice(start, end),
      } },
    };
  }
  const view: EngineEventDeps = {
    ...deps,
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
        const messages = next.messages === local.bySession[key].messages
          ? original.messages
          : appendRows([...original.messages.slice(0, start), ...next.messages], original.messages.slice(end));
        end = start + next.messages.length;
        return {
          ...patch,
          bySession: { ...patch.bySession, [key]: {
            ...next, messages,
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
  let index = target?.streaming ? existing.length - 1 : -1;
  while (index >= 0 && existing[index].role !== "user") index--;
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

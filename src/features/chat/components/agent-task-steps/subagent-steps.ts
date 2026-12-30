import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { type Message } from "@/lib/ipc";
import { argText, factsOf, parseTimestampMs, runRowsOf, statusRowDispatches, topLevelResultText } from "./history";
import {
  agentState,
  dispatchIdsFromProgress,
  dispatchRefsByIndex,
  extractSubagentTaskInfo,
  isCompleteJobsRoster,
  isSubagentToolLabel,
  jobResultsFromResult,
  jobStatesFromResult,
  reportedActivity,
  reportedModel,
  resolveDispatch,
  toolHead,
  waitIdsFromArgs,
} from "./subagent-protocol";
import type { AgentTaskStep, AgentTaskStepState, SubagentRef } from "./types";
import { resultIndicatesFailure } from "./shell-commands";

/**
 * Fold subagent tool rows across the session into panel steps.
 * Steps in prior turns are settled/complete; current-turn steps stay active
 * while streaming until tool result returns or subsequent assistant response arrives.
 *
 * A call is counted by the subagents it names, not by the call itself: one
 * `task` can dispatch four agents ("Spawned 4 background agents") and one
 * `hub` wait can cover them again, so a per-call count showed 2 where four
 * were running. Ids name the subagent, so a later wait on them adds nothing.
 */
export function deriveAgentTaskSteps(
  messages: Message[],
  streaming: boolean,
  engine: string,
): AgentTaskStep[] {
  const { turnStart, tools, signals } = runRowsOf(messages);
  const hub = engine === "pi" || engine === "omp";
  // Only pi/omp have a cross-turn roster. Claude's independent native tasks
  // are applied by the graph after this fold, by original tool call id.

  // Pass 1 — one state per allocated agent. Dispatch progress supplies the
  // identity; later tool and hidden snapshots advance that identity's state.
  // `observed` holds the ids a row explicitly reported a state for; the
  // initial "spawned in this turn" fallback is an inference and must not
  // outrank a later reply's completion inference.
  const states = new Map<string, AgentTaskStepState>();
  const activeIds = new Set<string>();
  const observed = new Set<string>();
  const setAgentState = (id: string, state: AgentTaskStepState) => {
    states.set(id, state);
    if (state === "active") activeIds.add(id);
    else activeIds.delete(id);
  };
  // Per-agent final reports, populated from the same job snapshots `states`
  // reads from — purely additive, never influences settlement.
  const results = new Map<string, string>();
  const reportedSteps = new Map<string, AgentTaskStep["activity"]>();
  const reportedModels = new Map<string, string>();
  // Only unique requested names can supply a fallback for legacy wait ids.
  const dispatched = new Map<string, SubagentRef>();
  // Ids a `hub` call names on its own, gathered before any remap decision: a
  // wait naming both "PluginReview" and "PluginReview-2" is two live agents
  // (an original and its re-spawn), not one agent under two names.
  const waitNamed = new Set<string>();
  // Bind aliases to this dispatch entry, not its requested name: two calls
  // can request the same name and receive different allocated agent ids.
  const runtimeIds = new Map<SubagentRef, string>();
  const runtimeDispatches = new Map<string, SubagentRef>();
  const refsByMessage = new Map<Message, SubagentRef[]>();
  const dispatchesByMessage = new Map<Message, (SubagentRef | undefined)[]>();
  const dispatchMessages = new Map<SubagentRef, Message>();
  const dispatchesByCall = new Map<string, (SubagentRef | undefined)[] | null>();
  // History rows carry no `toolCallId`; a hidden dispatch result re-read from
  // the transcript binds by its own `tasks[]` arguments instead. Distinct
  // dispatches pass different assignments, so only an exact argument match
  // qualifies, and a repeated argument is ambiguous.
  const dispatchArgs = new Map<string, number>();
  const dispatchesByArgs = new Map<string, (SubagentRef | undefined)[] | null>();
  const dispatchNames = new Set<string>();
  const repeatedNames = new Set<string>();
  let canDelegate = false;
  for (const { row: message } of tools) {
    const facts = factsOf(message);
    const dispatch = isSubagentToolLabel(message.text);
    const refs = dispatch ? (facts.refs ??= dispatchRefsByIndex(message.args)) : [];
    const waitIds = hub && /^hub(?:\s|·|$)/i.test(message.text.trim())
      ? (facts.waitIds ??= waitIdsFromArgs(message.args)) : [];
    for (const id of waitIds) waitNamed.add(id);
    const hasDispatch = refs.some((ref) => ref !== undefined);
    if (dispatch || waitIds.length) canDelegate = true;
    if (!hasDispatch) continue;
    dispatchesByMessage.set(message, refs);
    for (const ref of refs) {
      if (!ref) continue;
      dispatchMessages.set(ref, message);
      if (dispatchNames.has(ref.id)) repeatedNames.add(ref.id);
      dispatchNames.add(ref.id);
    }
    const callId = argText(message.toolCallId);
    if (callId) {
      dispatchesByCall.set(callId, dispatchesByCall.has(callId) ? null : refs);
      continue;
    }
    // A transcript re-read drops the call id from both the dispatch and its
    // result, so only such rows may bind by arguments: a live hidden row that
    // lost its id is a different call, even when the arguments coincide.
    const args = (facts.argsKey ??= JSON.stringify(message.args ?? null));
    dispatchArgs.set(args, (dispatchArgs.get(args) ?? 0) + 1);
    dispatchesByArgs.set(args, refs);
  }
  // A fresh dispatch owns its own assignment even if the previous one never
  // received a per-job status. A wait can still refer to the same dispatch.
  if (!canDelegate) return [];
  const owners = new Map<string, SubagentRef>();
  const waitOwners = new Map<SubagentRef, SubagentRef>();
  const evidenceTime = new Map<string, number>();
  const priorTerminalTime = new Map<string, number>();
  const priorDispatchTime = new Map<string, number>();
  const staleDispatches = new WeakSet<Message>();
  const redispatchTime = new Map<string, number>();
  // Hidden OMP status rows contain a job name and receipt time, but no dispatch
  // identity. A same-name retry needs either a dispatch binding from the
  // source transcript or a timestamp at/after the retry, never a receipt in
  // the gap between the old terminal report and the new dispatch.
  const ambiguousStatusIds = new Set<string>();
  const archived = new Map<SubagentRef, {
    state?: AgentTaskStepState; observed: boolean; result?: string; activity?: AgentTaskStep["activity"]; model?: string;
  }>();
  for (const { row: message, index: i } of signals) {
    // The adapters also emit dedicated status rows. A jobs array in an
    // unrelated tool's output cannot change the state of another call.
    const rosterTool = hub && /^hub(?:\s|·|$)/i.test(message.text.trim());
    if (message.role !== AGENT_STATUS_ROLE && !rosterTool && !dispatchesByMessage.has(message)) continue;
    const facts = factsOf(message);
    if (message.role === "tool") {
      const refs = dispatchesByMessage.get(message) ?? [];
      for (const [ref, id] of (facts.progress ??= dispatchIdsFromProgress(refs, message.result))) runtimeIds.set(ref, id);
      for (const ref of refs) {
        if (!ref) continue;
        const id = runtimeIds.get(ref) ?? ref.id;
        const previous = owners.get(id);
        if (previous && previous !== ref && (runtimeIds.get(previous) ?? previous.id) === id) {
          ambiguousStatusIds.add(id);
          const time = evidenceTime.get(id);
          if (time !== undefined) priorTerminalTime.set(id, time);
          else priorTerminalTime.delete(id);
          const previousDispatch = dispatchMessages.get(previous);
          if (previousDispatch) {
            staleDispatches.add(previousDispatch);
            const previousDispatchTime = parseTimestampMs(previousDispatch.ts);
            if (previousDispatchTime !== undefined) priorDispatchTime.set(id, previousDispatchTime);
          }
          const dispatchTime = parseTimestampMs(message.ts);
          if (dispatchTime !== undefined) redispatchTime.set(id, dispatchTime);
          else redispatchTime.delete(id);
          archived.set(previous, {
            state: states.get(id), observed: observed.has(id), result: results.get(id),
            activity: reportedSteps.get(id), model: reportedModels.get(id),
          });
          activeIds.delete(id);
          states.delete(id);
          observed.delete(id);
          evidenceTime.delete(id);
          results.delete(id);
          reportedSteps.delete(id);
          reportedModels.delete(id);
          runtimeDispatches.set(id, ref);
        }
        owners.set(id, ref);
      }
    }
    // A late result with an explicit dispatch identity belongs to that run.
    // Never apply the old generation's terminal/report to its same-name retry.
    const callId = argText(message.toolCallId);
    const args = (facts.argsKey ??= JSON.stringify(message.args ?? null));
    const boundRefs = message.role === AGENT_STATUS_ROLE
      ? callId ? dispatchesByCall.get(callId) : dispatchArgs.get(args) === 1 ? dispatchesByArgs.get(args) : undefined
      : undefined;
    const staleIds = new Set<string>();
    for (const ref of boundRefs ?? []) {
      if (ref && archived.has(ref)) staleIds.add(runtimeIds.get(ref) ?? ref.id);
      if (ref && archived.has(ref)) staleIds.add(ref.id);
    }
    const reportTime = parseTimestampMs(message.ts);
    const accepts = (id: string) => {
      if (staleIds.has(id) || staleIds.has(runtimeDispatches.get(id)?.id ?? "")) return false;
      if (message.role !== AGENT_STATUS_ROLE) return true;
      const boundToCurrentRun = boundRefs?.some((ref) =>
        ref && !archived.has(ref) && (runtimeIds.get(ref) ?? ref.id) === id,
      );
      if (boundToCurrentRun) return true;
      if (ambiguousStatusIds.has(id) && !boundToCurrentRun) {
        // A page without its own dispatch record cannot identify the run a
        // receipt belongs to. Fall through to the clock check below instead
        // of rejecting the retry's own completion.
        const sourceDispatch = statusRowDispatches.get(message)?.get(id);
        if (sourceDispatch) {
          const owner = owners.get(id);
          const currentDispatch = owner && dispatchMessages.get(owner);
          if (!currentDispatch || staleDispatches.has(sourceDispatch)) return false;
          if (JSON.stringify(sourceDispatch.args ?? null) !== JSON.stringify(currentDispatch.args ?? null)) return false;
          const sourceTime = parseTimestampMs(sourceDispatch.ts);
          const sameDispatch = sourceDispatch === currentDispatch;
          // In the source transcript a retry dispatch follows the previous
          // run's terminal report; identical args cannot separate the runs.
          const previousBoundary = priorTerminalTime.get(id) ?? priorDispatchTime.get(id);
          if (!sameDispatch && sourceTime !== undefined && previousBoundary !== undefined &&
            sourceTime <= previousBoundary) {
            const retryTime = redispatchTime.get(id);
            if (reportTime === undefined || reportTime <= previousBoundary ||
              retryTime === undefined || reportTime < retryTime) return false;
          }
          return true;
        }
        const previousTerminal = priorTerminalTime.get(id);
        const currentDispatch = redispatchTime.get(id);
        if (
          reportTime === undefined ||
          previousTerminal === undefined ||
          currentDispatch === undefined ||
          reportTime <= previousTerminal ||
          reportTime < currentDispatch
        ) return false;
      }
      return !(reportTime !== undefined && priorTerminalTime.has(id) && reportTime <= priorTerminalTime.get(id)!);
    };
    const snapshot = (facts.jobStates ??= jobStatesFromResult(message.result));
    // A rejected dispatch can have only a tool-level error. A refresh bound
    // by call or arguments can deliver that error after a same-name retry.
    const dispatch = message.role === "tool" ? dispatchesByMessage.get(message) : boundRefs;
    const launchStatus = agentState((message.result as { status?: unknown } | null)?.status);
    const launchFailure = resultIndicatesFailure(message.result) ? "failed"
      : launchStatus === "stopped" || launchStatus === "paused" ? launchStatus : undefined;
    if (dispatch && !snapshot.size && launchFailure) {
      const result = dispatch.length === 1 ? topLevelResultText(message.result) : undefined;
      for (const ref of dispatch) {
        if (!ref) continue;
        const previous = archived.get(ref);
        if (previous) {
          previous.state = launchFailure;
          previous.observed = true;
          previous.result = result ?? previous.result;
          continue;
        }
        const id = runtimeIds.get(ref) ?? ref.id;
        if (owners.get(id) !== ref) continue;
        setAgentState(id, launchFailure);
        observed.add(id);
        if (result) results.set(id, result);
        if (reportTime !== undefined) evidenceTime.set(id, reportTime);
      }
    }
    const roster = (facts.roster ??= isCompleteJobsRoster(message));
    if (roster) {
      for (const id of activeIds) {
        if (accepts(id) && !snapshot.has(id)) {
          setAgentState(id, "complete");
          observed.add(id);
        }
      }
    }
    for (const [id, state] of snapshot) {
      if (!accepts(id)) continue;
      setAgentState(id, state);
      if (reportTime !== undefined) {
        evidenceTime.set(id, reportTime);
        const owner = runtimeDispatches.get(id);
        if (owner) evidenceTime.set(owner.id, reportTime);
      }
      observed.add(id);
    }
    const resultSnapshot = (facts.jobResults ??= jobResultsFromResult(message.result));
    for (const [id, text] of resultSnapshot) if (accepts(id)) results.set(id, text);
    const details = message.result && typeof message.result === "object"
      ? (message.result as { details?: Record<string, unknown> }).details : undefined;
    for (const bucket of [details?.jobs, details?.peers, details?.progress]) {
      if (!Array.isArray(bucket)) continue;
      for (const report of bucket) {
        if (!report || typeof report !== "object") continue;
        const id = argText(report.id) ?? argText(report.agentId) ?? argText(report.jobId);
        const steps = reportedActivity(report);
        if (id && accepts(id) && steps) reportedSteps.set(id, steps);
        const model = reportedModel(report);
        if (id && accepts(id) && model) reportedModels.set(id, model);
      }
    }
    if (message.role === AGENT_STATUS_ROLE) {
      // Refreshes can carry a tool result as a hidden row with a new seq.
      // Bind it to its own dispatch by call id, or — for history rows that
      // have none — by the dispatch arguments it carries.
      if (boundRefs) {
        for (const [ref, id] of dispatchIdsFromProgress(boundRefs, message.result)) {
          runtimeIds.set(ref, id);
          if (!runtimeDispatches.has(id)) runtimeDispatches.set(id, ref);
        }
      }
    }
    if (message.role !== "tool") continue;
    const dispatchRefs = dispatchesByMessage.get(message) ?? [];
    const waitIds = hub ? facts.waitIds ?? [] : [];
    if (!dispatchRefs.length && !waitIds.length) continue;
    const refs = dispatchRefs.filter((ref): ref is SubagentRef => ref !== undefined);
    for (const ref of refs) {
      if (!repeatedNames.has(ref.id)) dispatched.set(ref.id, ref);
      const id = runtimeIds.get(ref) ?? ref.id;
      if (!runtimeDispatches.has(id)) runtimeDispatches.set(id, ref);
    }
    for (const id of waitIds) {
      const ref = { id };
      refs.push(ref);
      const owner = owners.get(id);
      if (owner) waitOwners.set(ref, owner);
    }
    refsByMessage.set(message, refs);
    if (i >= turnStart) {
      for (const ref of refs) {
        const id = runtimeIds.get(ref) ?? ref.id;
        if (!states.has(id)) setAgentState(id, "active");
      }
    }
    // Old transcripts have no progress identity. Preserve their wait-based
    // suffix inference, but never override an id confirmed by the dispatch.
    for (const id of waitIds) {
      if (dispatched.has(id) || runtimeDispatches.has(id)) continue;
      const base = id.replace(/-\d+$/, "");
      const source = dispatched.get(base);
      if (base === id || !source || repeatedNames.has(base) || waitNamed.has(base) || runtimeIds.has(source)) continue;
      runtimeIds.set(source, id);
      runtimeDispatches.set(id, source);
    }
  }

  // Pass 2 — display order: one step per agent, first naming wins.
  const steps: AgentTaskStep[] = [];
  const seen = new Set<string | SubagentRef>();
  // The settle checks only ever look forward. Index the next reply/boundary row
  // once so a long session stays linear instead of O(tool rows × messages).
  const nextSettleRow = new Int32Array(messages.length + 1).fill(-1);
  const nextAssistantRow = new Int32Array(messages.length + 1).fill(-1);
  let settleAt = -1;
  let assistantAt = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    nextSettleRow[i] = settleAt;
    nextAssistantRow[i] = assistantAt;
    const role = messages[i].role;
    if (role === "assistant") assistantAt = i;
    if (role === "assistant" || role === "thinking") settleAt = i;
  }

  for (const { row: message, index: i } of tools) {
    // Naming ids is itself proof of delegation (`hub` waits carry a generic
    // "hub ·…" label the name heuristic cannot classify).
    const refs = refsByMessage.get(message) ?? [];
    const declaresTaskList =
      !!message.args &&
      typeof message.args === "object" &&
      Object.prototype.hasOwnProperty.call(message.args, "tasks");
    if (refs.length === 0 && (declaresTaskList || !isSubagentToolLabel(message.text))) continue;

    const isCurrentTurn = i >= turnStart;
    // A sibling tool, hidden status or parent delta cannot settle an
    // identified call. Only legacy rows have to infer it from later output.
    const settled = !isCurrentTurn || !streaming || message.result !== undefined ||
      (!message.toolCallId && (engine === "claude" ? i + 1 < messages.length : nextSettleRow[i] !== -1));
    const hasLaterAssistant = nextAssistantRow[i] !== -1;

    const info = extractSubagentTaskInfo(message);
    const interrupted = message.toolInterrupted && message.result === undefined;
    const state = interrupted ? "stopped" : settled ? "complete" : "active";
    const startedAtMs = parseTimestampMs(message.ts);
    const nextRowTs = nextSettleRow[i] !== -1 ? parseTimestampMs(messages[nextSettleRow[i]].ts) : undefined;
    if (refs.length === 0) {
      const reported = agentState((message.result as { status?: unknown } | null)?.status);
      const soloState = resultIndicatesFailure(message.result) ? "failed"
        : reported === "active" && (!isCurrentTurn || !streaming) ? "stopped" : reported ?? state;
      steps.push({
        key: String(message.seq),
        label: info.label,
        state: soloState,
        sourceSeq: message.seq,
        activity: reportedActivity(message.result),
        subagentType: info.subagentType,
        model: info.model,
        detail: info.detail,
        // 单独一次工具调用本身就是这个“子智能体”，它自己的 result 就是
        // 最终汇报——没有批量派发那种拆不清是谁的结果的问题。
        result: message.result !== undefined ? topLevelResultText(message.result) : undefined,
        ...(startedAtMs !== undefined ? { startedAtMs } : {}),
        ...(soloState === "complete" && nextRowTs !== undefined ? { endedAtMs: nextRowTs } : {}),
      });
      continue;
    }
    const dispatchCount = dispatchesByMessage.get(message)?.filter(Boolean).length ?? 0;
    for (const [index, ref] of refs.entries()) {
      const runtimeId = runtimeIds.get(ref) ?? ref.id;
      // A worker name is reusable. Deduplicate a wait against the dispatch
      // it followed, keeping two dispatches distinct even without progress.
      const owner = index < dispatchCount ? ref : waitOwners.get(ref) ?? runtimeDispatches.get(runtimeId);
      const previous = owner && archived.get(owner);
      const seenKey = owner ?? runtimeId;
      if (seen.has(seenKey)) continue;
      seen.add(seenKey);
      const source = owner ?? resolveDispatch(ref.id, dispatched);
      const hasReport = previous ? previous.observed : observed.has(runtimeId);
      const lastState = previous ? previous.state : states.get(runtimeId);
      // A dispatch with no later reply may still be running after its turn
      // settles; only that fallback outranks the settle inference.
      const reportedState = hasReport || (!hasLaterAssistant && lastState === "active") ? lastState : undefined;
      const finalState = interrupted && !hasReport ? "stopped"
        : !hub && (!isCurrentTurn || !streaming) && reportedState === "active"
          ? "complete"
          : reportedState ?? state;
      const pending = hub && !previous && isCurrentTurn && !hasReport;
      const dispatchedModel = ref.model ?? source?.model
        // The app-server's synthetic Codex dispatch puts the model in tasks[].agent.
        ?? (engine === "codex" && message.text === "spawn_agent" ? ref.agent : undefined);
      steps.push({
        // The engine can allocate a new name after the chip is selected.
        // Keep its dispatch position as the identity across that update.
        key: index < dispatchCount ? `${message.seq}:dispatch:${index}` : `${message.seq}:wait:${ref.id}`,
        label: ref.label && ref.label !== ref.id ? ref.label : runtimeId,
        state: finalState,
        sourceSeq: message.seq,
        activity: previous ? previous.activity : reportedSteps.get(runtimeId),
        ...(pending ? { pending } : {}),
        subagentType: ref.agent ?? source?.agent ?? info.subagentType ?? toolHead(message.text),
        model: (previous ? previous.model : reportedModels.get(runtimeId)) ?? dispatchedModel ?? info.model,
        detail: ref.detail ?? source?.detail ?? info.detail,
        // 优先用按 job id 拆分出来的结果（hub wait/roster 场景，能精确对应
        // 到某一个子智能体）；批量派发里拆不开时，只有只派了一个 agent 的批次
        // 才退回用派发工具自己的 result 兜底，避免把一整批的共享结果
        // 错挂到某一个 agent 名下。
        result: (previous ? previous.result : results.get(runtimeId)) ?? (refs.length === 1 ? topLevelResultText(message.result) : undefined),
        ...(startedAtMs !== undefined ? { startedAtMs } : {}),
        ...(finalState === "complete" && nextRowTs !== undefined ? { endedAtMs: nextRowTs } : {}),
      });
    }
  }
  return steps;
}

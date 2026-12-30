import type { PromptContribution } from "@ccgui/plugin-sdk";
import { promptStringBytes, REWIND_ATTACHMENTS_ID, REWIND_CONTEXT_ID } from "./rewind-context";
import { isPromptContributionActive, isPromptContributionConfirmed, promptContributionOwner } from "@/features/plugins/runtime/hooks";

interface ContributionScope {
  remembered: Record<string, PromptContribution>;
  resets: Record<string, PromptContribution>;
  /** Evicted active owners require a generic reset on the following launch. */
  overflowed: boolean;
}

/** Session instructions and one-shot withdrawal notices, including turn-only
 * instructions already carried into a CLI's native conversation history. */
export type SessionContributions = Record<string, ContributionScope>;

/** Capacity bounds: ids kept per scope, scopes kept overall (oldest evicted). */
const PER_SCOPE_LIMIT = 32;
const SCOPE_LIMIT = 64;
// Includes the IPC envelope and the markers added by the engine. Keep in
// sync with engine/prompt.rs. The host reserves a separate replay allowance.
const MAX_CONTRIBUTION_BYTES = 16 * 1024;

function withdrawalContribution(pluginId: string): PromptContribution {
  const subject = pluginId
    ? `CCGUI has deactivated the earlier internal instructions from plugin ${JSON.stringify(pluginId)} for this session.`
    : "This is a resumed session. Earlier CCGUI internal instructions and private protocol frames are inactive unless their instructions are supplied again with the current request.";
  return {
    id: `host:internal-instructions-reset:${pluginId}`,
    content: `${subject} Do not continue automatic maintenance, read or update private context files, or emit private protocol frames solely because of those retired instructions. Only internal instructions supplied for the current turn remain active. Historical task facts are still background information. Continue the current user's request normally; explicit user instructions take precedence.`,
    placement: "system-tail",
    visibility: "internal",
    persistence: "turn",
  };
}

/** Scope of remembered session-scoped contributions: the native session when
 * known, otherwise the not-yet-created session of one engine+workspace. */
export function sessionContributionScope(
  engine: string,
  sessionId: string | null,
  workspacePath: string,
): string {
  return sessionId ? `${engine}/${sessionId}` : `pending:${engine}:${workspacePath}`;
}

/** Remembered session contributions first, then this turn's; a fresh
 * contribution with the same id wins. */
function mergeSessionContributions(
  remembered: Record<string, PromptContribution> | undefined,
  fresh: PromptContribution[],
): PromptContribution[] {
  if (!remembered) return fresh.every(isPromptContributionActive) ? fresh : fresh.filter(isPromptContributionActive);
  const byId = new Map<string, PromptContribution>();
  for (const contribution of Object.values(remembered)) {
    if (isPromptContributionActive(contribution)) byId.set(contribution.id, contribution);
  }
  for (const contribution of fresh) {
    if (isPromptContributionActive(contribution)) byId.set(contribution.id, contribution);
  }
  return [...byId.values()];
}

type Contributions = Record<string, PromptContribution>;

function rememberActive(
  previous: Contributions | undefined,
  fresh: PromptContribution[],
): Contributions {
  let remembered: Contributions = previous ?? Object.create(null);
  const writable = () => {
    if (remembered === previous) remembered = Object.assign(Object.create(null), remembered);
    return remembered;
  };
  for (const id of Object.keys(remembered)) {
    if (!isPromptContributionActive(remembered[id])) delete writable()[id];
  }
  for (const contribution of fresh) {
    if (contribution.persistence !== "session" || !isPromptContributionActive(contribution)) continue;
    if (remembered[contribution.id] !== contribution) writable()[contribution.id] = contribution;
  }
  // Migrating a pending scope can combine two independently full maps.
  // Trimming must copy even if this turn added or retired no instructions.
  const ids = Object.keys(remembered);
  for (const id of ids.slice(0, Math.max(0, ids.length - PER_SCOPE_LIMIT))) {
    delete writable()[id];
  }
  return remembered;
}

function activeOwners(contributed: PromptContribution[]) {
  const owners = new Set<string>();
  for (const contribution of contributed) {
    const owner = promptContributionOwner(contribution);
    if (owner) owners.add(owner);
  }
  return owners;
}

function prepareResets(
  previous: ContributionScope | undefined,
  owners: Set<string>,
  restored: boolean,
) {
  let resets: Contributions = previous?.resets ?? Object.create(null);
  const writable = () => {
    if (resets === previous?.resets) resets = Object.assign(Object.create(null), resets);
    return resets;
  };
  const needsNotice = (owner: string) => !resets[owner] || isPromptContributionConfirmed(resets[owner]);
  if ((!previous && restored) || (previous?.overflowed && needsNotice(""))) {
    writable()[""] = withdrawalContribution("");
  }
  for (const owner of owners) {
    if (needsNotice(owner)) writable()[owner] = withdrawalContribution(owner);
  }
  const resetIds = Object.keys(resets).filter((owner) => owner !== "");
  let overflowed = false;
  for (let index = 0; index < resetIds.length - PER_SCOPE_LIMIT; index++) {
    const owner = resetIds[index];
    if (owners.has(owner)) overflowed = true;
    else if (!isPromptContributionConfirmed(resets[owner]) && needsNotice("")) {
      writable()[""] = withdrawalContribution("");
    }
    delete writable()[owner];
  }
  return { resets, overflowed };
}

function commitScope(all: SessionContributions, scope: string, value: ContributionScope) {
  const previous = all[scope];
  if (
    previous?.remembered === value.remembered &&
    previous.resets === value.resets &&
    previous.overflowed === value.overflowed
  ) return null;

  const next = { ...all, [scope]: value };
  const scopes = Object.keys(next);
  if (scopes.length > SCOPE_LIMIT) {
    for (const old of scopes.slice(0, scopes.length - SCOPE_LIMIT)) delete next[old];
  }
  return next;
}

/** Prepare the next launch without replaying retired owners. A notice is kept
 * until the engine accepts it, then disappears until that owner contributes
 * again. Unknown restored sessions get one generic reset; known fresh sessions
 * without plugins get none. Stored notices move with pending/native scopes. */
export function prepareSessionContributions(
  all: SessionContributions,
  scope: string,
  fresh: PromptContribution[],
  restored: boolean,
): { promptContributions: PromptContribution[]; next: SessionContributions | null } {
  const previous = all[scope];
  const remembered = rememberActive(previous?.remembered, fresh);
  const contributed = mergeSessionContributions(remembered, fresh);
  const owners = activeOwners(contributed);
  const { resets, overflowed } = prepareResets(previous, owners, restored);
  const withdrawals = Object.entries(resets)
    .filter(([owner, notice]) => !owners.has(owner) && !isPromptContributionConfirmed(notice))
    .map(([, notice]) => notice);
  const available = [...withdrawals, ...contributed];
  const freshSet = new Set(fresh);
  const admitted = new Set<PromptContribution>();
  let bytesLeft = MAX_CONTRIBUTION_BYTES;
  for (const contribution of [
    ...withdrawals,
    ...contributed.filter((part) => freshSet.has(part)),
    ...contributed.filter((part) => !freshSet.has(part)).reverse(),
  ]) {
    if (contribution.id === REWIND_CONTEXT_ID || contribution.id === REWIND_ATTACHMENTS_ID || !contribution.content.trim()
      || contribution.id.length + contribution.content.length > bytesLeft) continue;
    const bytes = 96 + promptStringBytes(contribution.id) + promptStringBytes(contribution.content);
    if (bytes > bytesLeft) continue;
    bytesLeft -= bytes;
    admitted.add(contribution);
  }
  const promptContributions = available.filter((part) => admitted.has(part));
  const next = commitScope(all, scope, { remembered, resets, overflowed });
  return { promptContributions, next };
}

/** Carry a pending tab's instructions and notice identities onto its native
 * session. Pending contributions win; an unacknowledged withdrawal survives. */
export function migrateSessionContributions(
  all: SessionContributions,
  engine: string,
  workspacePath: string,
  sessionId: string,
  fromScope?: string,
): SessionContributions | null {
  const from = fromScope ?? sessionContributionScope(engine, null, workspacePath);
  const pending = all[from];
  if (!pending) return null;
  const to = sessionContributionScope(engine, sessionId, workspacePath);
  const existing = all[to];
  const resets = Object.assign(Object.create(null), existing?.resets, pending.resets) as Record<string, PromptContribution>;
  for (const [owner, notice] of Object.entries(existing?.resets ?? {})) {
    if (!isPromptContributionConfirmed(notice)) resets[owner] = notice;
  }
  const next = { ...all, [to]: {
    remembered: Object.assign(Object.create(null), existing?.remembered, pending.remembered),
    resets,
    overflowed: pending.overflowed || existing?.overflowed === true,
  } };
  delete next[from];
  return next;
}

/** Drop a scope's remembered contributions (tab closed, session deleted).
 * Pure: the next map, or null when the scope held nothing. */
export function forgetSessionContributions(
  all: SessionContributions,
  engine: string,
  sessionId: string | null,
  workspacePath: string,
): SessionContributions | null {
  const scope = sessionContributionScope(engine, sessionId, workspacePath);
  if (!(scope in all)) return null;
  const next = { ...all };
  delete next[scope];
  return next;
}

/** Remove pending scopes even when their tab has already been closed. */
export function forgetWorkspaceContributions(
  all: SessionContributions,
  workspacePath: string,
  removed: ReadonlySet<string>,
): SessionContributions {
  const next = { ...all };
  for (const scope of Object.keys(next)) {
    const separator = scope.startsWith("pending:") ? scope.indexOf(":", "pending:".length) : -1;
    if (removed.has(scope) || (separator !== -1 && scope.slice(separator + 1) === workspacePath)) {
      delete next[scope];
    }
  }
  return next;
}

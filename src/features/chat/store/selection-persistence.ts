import type { SessionState } from "./stream";

// Order catalog reads against local selections without retaining a copy of
// every conversation while a plugin scan or an engine probe is outstanding.
let catalogRevision = 0;
export function nextCatalogRevision(): number {
  return ++catalogRevision;
}

// A pick is immutable and belongs to exactly one session. Its revision
// expires with the pick, even if the session key is later reused.
type ModelPick = NonNullable<SessionState["localModelPick"]>;
const pickRevisions = new WeakMap<ModelPick, number>();

export function recordModelPick(pick: ModelPick): ModelPick {
  pickRevisions.set(pick, nextCatalogRevision());
  return pick;
}

export function pickedAfter(pick: ModelPick | undefined, request: number): boolean {
  return !!pick && (pickRevisions.get(pick) ?? 0) > request;
}

// Bridge only the gap between a successful insert and the first bound
// catalog row. Subsequent writes still have to match the SQLite owner.
const firstBindings = new Map<string, string>();

export function noteFirstBinding(key: string, providerId: string, inserted: boolean): void {
  if (inserted) firstBindings.set(key, providerId);
  else forgetBinding(key);
}

export function confirmedBinding(key: string, providerId: string): boolean {
  return firstBindings.get(key) === providerId;
}

export function forgetBinding(key: string): void {
  firstBindings.delete(key);
}

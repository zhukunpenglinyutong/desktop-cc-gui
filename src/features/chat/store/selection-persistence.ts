import { ipc } from "@/lib/ipc";

// Order catalog reads against local selections without retaining a copy of
// every conversation while a plugin scan or an engine probe is outstanding.
let catalogRevision = 0;
export function nextCatalogRevision() {
  return ++catalogRevision;
}

export interface LaunchSelection {
  model: string | null;
  effort: string | null;
  provider: string | null;
}

/** Only write a local send's resolved choices. Engine reports can use bare
 * names and must never replace a user's provider or composite model id. */
export function rememberSelection(
  engine: string,
  sessionId: string,
  { model, effort, provider }: LaunchSelection,
) {
  if (model) void ipc.rememberSessionModel(engine, sessionId, model).catch(() => {});
  if (effort) void ipc.rememberSessionEffort?.(engine, sessionId, effort)?.catch(() => {});
  if (provider) void ipc.rememberSessionProvider?.(engine, sessionId, provider)?.catch(() => {});
}

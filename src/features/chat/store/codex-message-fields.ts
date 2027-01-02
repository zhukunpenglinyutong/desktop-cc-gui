import type { CodexMemoryCitation } from "@/lib/ipc";
import type { ChatEngineEvent } from "./engine-events";

export function codexMessageFields(event: ChatEngineEvent) {
  if (event.engine !== "codex") return;
  const citation = event.kind === "message"
    ? (event.data as { memoryCitation?: CodexMemoryCitation }).memoryCitation : undefined;
  return {
    ...(event.assistantItemId && { assistantItemKey: JSON.stringify([event.runId, event.assistantItemId]) }),
    ...(event.assistantPhase && { assistantPhase: event.assistantPhase }),
    ...(citation && { memoryCitation: citation }),
  };
}

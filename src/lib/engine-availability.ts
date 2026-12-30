import type { EngineInfo } from "@/lib/ipc";

type Detected = Pick<EngineInfo, "available" | "detection">;

/** False only once the CLI is known to be missing. While the backend still
 *  searches, or could not search everywhere, a send looks again by itself, so
 *  an engine the user picked stays usable. Automatic picks should prefer
 *  `available` engines and use this only when there are none. */
export function mayBeInstalled(engine: Detected): boolean {
  return (
    engine.available || engine.detection === "searching" || engine.detection === "failed"
  );
}

/** i18n key of the note next to an engine that was not found (yet). */
export function detectionNoteKey(engine: Detected): string | null {
  if (engine.available) return null;
  if (engine.detection === "searching") return "chat.engineSearching";
  if (engine.detection === "failed") return "chat.engineSearchFailed";
  return null;
}

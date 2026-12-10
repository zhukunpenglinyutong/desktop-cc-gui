import { ipc, type AppSettings } from "@/lib/ipc";

// updateAppSettings replaces the full snapshot. Serialize the read as well
// as the write so a subsequent sidebar action sees the previous result.
let pending = Promise.resolve();

/** Return the saved snapshot or the error. Optimistic callers may keep their
 * in-memory preference on failure. A null patch skips an unnecessary write. */
export function persistSettings(
  patch: (settings: AppSettings) => Partial<AppSettings> | null,
) {
  const result = pending.then(async () => {
    try {
      const current = await ipc.getAppSettings();
      const changes = patch(current);
      const settings = changes ? { ...current, ...changes } : current;
      if (changes) await ipc.updateAppSettings(settings);
      return { ok: true, settings } as const;
    } catch (error) {
      return { ok: false, error } as const;
    }
  });
  pending = result.then(() => undefined);
  return result;
}

/** Same write, but the caller needs the failure: a two-part selection save
 * must not report success when its persistent half was rejected. Shares the
 * queue above so it cannot race another full-snapshot settings write. */
export async function persistSettingsStrict(
  patch: (settings: AppSettings) => Partial<AppSettings>,
) {
  const result = await persistSettings(patch);
  if (!result.ok) throw result.error;
}

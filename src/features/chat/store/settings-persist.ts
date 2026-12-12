import { ipc, type AppSettings } from "@/lib/ipc";

/** Persist one app-settings patch; callers have already applied the in-memory
 * value, so a persist failure is non-fatal. */
export async function persistSettings(
  patch: (settings: AppSettings) => Partial<AppSettings>,
) {
  try {
    await persistSettingsStrict(patch);
  } catch {
    // Persist failure is non-fatal: the in-memory value still applies.
  }
}

/** Same write, but the caller needs the failure: a two-part selection save
 * must not report success when its persistent half was rejected. */
export async function persistSettingsStrict(
  patch: (settings: AppSettings) => Partial<AppSettings>,
) {
  const settings = await ipc.getAppSettings();
  await ipc.updateAppSettings({ ...settings, ...patch(settings) });
}

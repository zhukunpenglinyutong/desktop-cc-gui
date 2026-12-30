import { ipc, type AppSettings } from "@/lib/ipc";

// One queue per window. Settings IPC replaces the entire snapshot, so every
// writer must read inside the queue, even if its screen has already closed.
let pending = Promise.resolve();

export function readEditorSettings() {
  return pending.then(() => ipc.getAppSettings());
}

export function queueSettingsEdit<T>(edit: () => Promise<T>): Promise<T> {
  const result = pending.then(edit);
  // Keep rejection visible to the caller without blocking the next edit.
  pending = result.then(() => undefined, () => undefined);
  return result;
}

type SettingsEdit = (current: AppSettings) => Partial<AppSettings> | null;

export function updateSettings(edit: SettingsEdit) {
  return queueSettingsEdit(async () => {
    const current = await ipc.getAppSettings();
    const patch = edit(current);
    if (!patch) return current;
    const next = { ...current, ...patch };
    await ipc.updateAppSettings(next);
    return next;
  });
}

/** Sidebar actions use an explicit result so optimistic callers may retain
 * their in-memory preference while archive actions surface an error. */
export async function persistSettings(edit: SettingsEdit) {
  try {
    return { ok: true, settings: await updateSettings(edit) } as const;
  } catch (error) {
    return { ok: false, error } as const;
  }
}

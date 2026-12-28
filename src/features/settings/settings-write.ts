import { ipc } from "@/lib/ipc";

// General and Shortcuts both replace a full settings snapshot. Queue the read
// with its write, even if the previous editor has already unmounted.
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

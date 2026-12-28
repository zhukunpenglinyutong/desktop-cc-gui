import { invoke } from "../transport";

// Async Tauri commands can start out of call order. Preserve the caller's
// order for writes that could overwrite a newer choice and permission reads
// that must observe a pending write. Independent resources run in parallel.
export const persistenceTails = new Map<string, Promise<unknown>>();

export function invokePersisted<T>(
  key: string,
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  const previous = persistenceTails.get(key) ?? Promise.resolve();
  const result = previous.then(
    () => invoke<T>(command, args),
    () => invoke<T>(command, args),
  );
  // A failed request rejects its own caller, not every later write. Remove
  // the tail once idle so session/plugin keys do not accumulate indefinitely.
  const settled = result.then(
    () => undefined,
    () => undefined,
  );
  persistenceTails.set(key, settled);
  void settled.then(() => {
    if (persistenceTails.get(key) === settled) persistenceTails.delete(key);
  });
  return result;
}

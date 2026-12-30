import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { errorText } from "@/lib/errors";
import { ipc, type AppSettings } from "@/lib/ipc";
import { queueSettingsEdit } from "./settings-write";

/** The settings IPC writes the entire snapshot. Keep the read and the
 *  write together with the other settings editors. Committed edits survive
 *  navigation. Pairing and relay deployment provide their own eligibility
 *  checks for their sensitive or superseded operations. */
export function saveAccessSettings(patch: Partial<AppSettings>, isCurrent = () => true) {
  return queueSettingsEdit(async () => {
    if (!isCurrent()) return;
    const latest = await ipc.refreshAppSettings();
    if (!isCurrent()) return;
    const next = { ...latest, ...patch };
    // Only these explicit edits may change the backend-owned WAN settings.
    if ("webAuthEnabled" in patch) await ipc.updateAppSettings(next, "pairing");
    else if ("webRelayUrl" in patch) await ipc.updateAppSettings(next, "relayTarget");
    else await ipc.updateAppSettings(next);
    return next;
  });
}

export function usePageLifetime() {
  const mounted = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  return mounted;
}

/** Lock from the initial click, including the gap before React commits. */
export function useAccessTask() {
  const mounted = usePageLifetime();
  const active = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = useCallback(async (
    action: () => Promise<void>,
    report: (message: string | null) => void = setError,
  ) => {
    if (!mounted.current || active.current) return;
    active.current = true;
    setBusy(true);
    report(null);
    try {
      await action();
    } catch (reason) {
      if (mounted.current) report(errorText(reason));
    } finally {
      active.current = false;
      if (mounted.current) setBusy(false);
    }
  }, [mounted]);

  return { mounted, busy, error, run, setError };
}

/** The initial read, event-driven refresh and explicit command result
 *  compete for the same display. Only the newest may update the card. */
export function useAccessSnapshot<T>(initial: T, read: () => Promise<T>) {
  const mounted = usePageLifetime();
  const revision = useRef(0);
  const [value, setValue] = useState(initial);
  const [error, setError] = useState<string | null>(null);

  const publish = useCallback((next: T) => {
    if (!mounted.current) return;
    revision.current++;
    setValue(next);
    setError(null);
  }, [mounted]);

  const refresh = useCallback(async () => {
    if (!mounted.current) return;
    const id = ++revision.current;
    try {
      const next = await read();
      if (mounted.current && id === revision.current) publish(next);
    } catch (reason) {
      if (mounted.current && id === revision.current) setError(errorText(reason));
    }
  }, [mounted, publish, read]);

  useEffect(() => {
    void refresh();
    return () => { revision.current++; };
  }, [refresh]);

  return { value, error, publish, refresh };
}

import { newId } from "@/lib/id";
import type { EngineInfo } from "@/lib/ipc";
import type { ComposerPermission } from "@/components/application/ai-chat/permission-menu";
import { PERMISSION_PREF_KEY, type ActiveSession } from "./persistence";
import type { StoreSet } from "./context";

const PERMISSION_MODES: readonly ComposerPermission[] = [
  "auto",
  "manual",
  "plan",
  "bypass",
];

/** Persisted composer permission, validated against the known modes. */
export function readPermissionPref(): ComposerPermission {
  const raw = localStorage.getItem(PERMISSION_PREF_KEY);
  return PERMISSION_MODES.includes(raw as ComposerPermission)
    ? (raw as ComposerPermission)
    : "auto";
}

/** Do not inherit another tab's plan or full-access selection. */
export function tabPermission(
  engine: string,
  tab: ActiveSession | null,
  preference: ComposerPermission,
): ComposerPermission {
  if (engine !== "codex") return preference;
  const selected = tab?.engine === engine ? tab.permission : undefined;
  return selected && PERMISSION_MODES.includes(selected) ? selected : "auto";
}

export function queuePermissions(tab: ActiveSession, permission: ComposerPermission) {
  const visible = tabPermission(tab.engine, tab, permission);
  // A deleted permission record cannot authorize full access from an old tab.
  const fallback = tab.engine === "codex" && tab.sessionId && visible === "bypass"
    ? { ...tab, permission: "auto" as const } : tab;
  const saved = tabPermission(tab.engine, restoreCodexPermission(fallback), permission);
  return { visible, saved, revision: permissionRevision(tab) };
}

// A native session can be opened from two different workspaces. sessionKey
// deliberately shares its transcript, but its permissions must stay separate.
const PERMISSION_PREFIX = "ccgui-next.codexPermission:v1:";

function permissionKey(workspacePath: string, sessionId: string) {
  return PERMISSION_PREFIX + JSON.stringify([workspacePath, sessionId]);
}

// Keep mode and revision in one storage write. An intervening change must be
// visible even when both cross-window storage notifications are still queued.
function storedMode(record: string | null) {
  const value = record?.split(":", 1)[0];
  return PERMISSION_MODES.find(mode => mode === value);
}

export function permissionRevision(tab: ActiveSession): string | null | undefined {
  if (tab.engine !== "codex" || !tab.sessionId || !tab.workspacePath) return undefined;
  try {
    return localStorage.getItem(permissionKey(tab.workspacePath, tab.sessionId));
  } catch {
    return null;
  }
}

// Reading storage after compaction can miss a revoke followed by a restore.
// Observe each transition for the initiating workspace until the send settles.
export function watchCompactionPermission(
  tab: ActiveSession,
  initial: ComposerPermission,
  invalidate: () => void,
) {
  if (tab.engine !== "codex" || !tab.sessionId || typeof window === "undefined") return () => {};
  const key = permissionKey(tab.workspacePath, tab.sessionId);
  const onStorage = (event: StorageEvent) => {
    if (event.storageArea && event.storageArea !== window.localStorage) return;
    if (event.key === null || (event.key === key && storedMode(event.newValue) !== initial)) invalidate();
  };
  window.addEventListener("storage", onStorage);
  return () => window.removeEventListener("storage", onStorage);
}

export function rememberCodexPermission(tab: ActiveSession, onlyIfMissing = false) {
  if (tab.engine !== "codex" || !tab.sessionId || !tab.workspacePath) return;
  const key = permissionKey(tab.workspacePath, tab.sessionId);
  const mode = tabPermission(tab.engine, tab, "auto");
  try {
    const saved = localStorage.getItem(key);
    if (storedMode(saved) === mode || (onlyIfMissing && saved !== null)) return;
    // Explicit auto also supersedes permissions in older open-tab snapshots.
    localStorage.setItem(key, mode + ":" + newId());
  } catch {
    try { localStorage.removeItem(key); } catch { /* Storage unavailable. */ }
  }
}

/** Read the current record, since several changes can precede a storage event. */
export function watchCodexPermissions(
  set: StoreSet,
  onTransition: (tab: ActiveSession | null, permission: ComposerPermission) => void,
) {
  if (typeof window === "undefined") return () => {};
  const onStorage = (event: StorageEvent) => {
    if (event.key !== null && !event.key.startsWith(PERMISSION_PREFIX)) return;
    const observed = storedMode(event.newValue) ?? "auto";
    const transitions: ActiveSession[] = [];
    if (event.key && observed !== "bypass") {
      try {
        const parts: unknown = JSON.parse(event.key.slice(PERMISSION_PREFIX.length));
        if (Array.isArray(parts) && parts.length === 2 && parts.every(item => typeof item === "string")) {
          transitions.push({ engine: "codex", workspacePath: parts[0], sessionId: parts[1] });
        }
      } catch {
        return;
      }
    } else if (event.key === null) {
      onTransition(null, "auto");
    }
    set(state => {
      let active = state.active;
      let changed = false;
      const openTabs = state.openTabs.map(tab => {
        if (tab.engine !== "codex" || !tab.sessionId ||
            (event.key !== null && permissionKey(tab.workspacePath, tab.sessionId) !== event.key)) return tab;
        // A later write may have restored the old value. The intervening
        // permission change still cancels an automatic queue launch.
        if (tabPermission("codex", tab, "auto") !== observed) transitions.push(tab);
        const updated = restoreCodexPermission({ ...tab, permission: "auto" });
        if (updated.permission === tab.permission) return tab;
        changed = true;
        if (active?.engine === tab.engine && active.sessionId === tab.sessionId &&
            active.workspacePath === tab.workspacePath) active = updated;
        return updated;
      });
      return changed ? { openTabs, active } : state;
    });
    for (const tab of transitions) onTransition(tab, observed);
  };
  window.addEventListener("storage", onStorage);
  return () => window.removeEventListener("storage", onStorage);
}

export function restoreCodexPermission(tab: ActiveSession): ActiveSession {
  if (tab.engine !== "codex" || !tab.sessionId || !tab.workspacePath) return tab;
  try {
    const saved = localStorage.getItem(permissionKey(tab.workspacePath, tab.sessionId));
    const permission = storedMode(saved);
    if (permission) return { ...tab, permission };
  } catch {
    // Keep the new tab's default if local storage is unavailable.
  }
  return tab;
}

export function forgetCodexPermissions(target: { sessionId: string } | { workspacePath: string }) {
  try {
    for (let index = localStorage.length - 1; index >= 0; index--) {
      const key = localStorage.key(index);
      if (!key?.startsWith(PERMISSION_PREFIX)) continue;
      let parts: unknown;
      try {
        parts = JSON.parse(key.slice(PERMISSION_PREFIX.length));
      } catch {
        continue;
      }
      if (!Array.isArray(parts) || parts.length !== 2) continue;
      if ("workspacePath" in target ? parts[0] === target.workspacePath : parts[1] === target.sessionId) {
        localStorage.removeItem(key);
      }
    }
  } catch {
    // Storage may be disabled in a web client.
  }
}

/** The mode actually sent for an engine: the user's pick when the engine
 * honors it, else the engine's first supported mode (same fallback the
 * Rust side applies). */
export function effectivePermission(
  engines: EngineInfo[],
  engine: string,
  selected: ComposerPermission,
): ComposerPermission {
  const supported = engines.find((e) => e.id === engine)?.permissions;
  if (!supported || supported.length === 0) return selected;
  return supported.includes(selected)
    ? selected
    : (supported[0] as ComposerPermission);
}

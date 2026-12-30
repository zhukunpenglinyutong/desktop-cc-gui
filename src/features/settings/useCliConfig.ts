import { useChatStore } from "@/features/chat/store";
import {
  useCallback,
  useEffect,
  useMemo,
  useLayoutEffect,
  useRef,
  useState,
  type Dispatch,
  type SetStateAction,
} from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { ipc, type CcSwitchStatus, type CliConfig, type OfficialConfigDraft } from "@/lib/ipc";
import { newId } from "@/lib/id";
import { pickFile } from "@/lib/platform";
import {
  PSEUDO_DISABLED,
  PSEUDO_LOCAL,
  notifyCliConfigChanged,
  providerEntries,
  stripConventionEnv,
  type EngineId,
  type ProviderEntry,
} from "./providers";
import type { ProviderFormValue } from "./ProviderDialog";
import { errorText } from "@/lib/errors";

/** Add (no entry) or edit (with entry) dialog state. */
type DialogState = { entry?: ProviderEntry } | null;

export interface CliConfigState {
  t: TFunction;
  config: CliConfig | null;
  engine: EngineId;
  error: string | null;
  notice: string | null;
  busy: boolean;
  dialog: DialogState;
  setDialog: Dispatch<SetStateAction<DialogState>>;
  pendingDelete: ProviderEntry | null;
  setPendingDelete: Dispatch<SetStateAction<ProviderEntry | null>>;
  /** 官方配置 edit dialog open state (claude/codex/kimi/grok only). */
  officialEditing: boolean;
  setOfficialEditing: Dispatch<SetStateAction<boolean>>;
  /** Save the edited official files; returns the error message (dialog
   *  stays open) or null on success (dialog closed). Backend re-validates. */
  saveOfficialConfig: (files: OfficialConfigDraft[], confirmedPaths: string[]) => Promise<string | null>;
  ccStatus: CcSwitchStatus | null;
  currentId: string;
  enabled: boolean;
  entries: ProviderEntry[];
  officialActive: boolean;
  mutate: <T>(fn: () => Promise<T>) => Promise<T | undefined>;
  activate: (id: string) => void;
  saveProvider: (value: ProviderFormValue) => void;
  confirmDelete: () => void;
  syncCcSwitch: (target: string) => Promise<void>;
  importCcSwitchFile: () => Promise<void>;
  dismissCcSwitch: () => void;
}

function providerPayload(engine: EngineId, dialog: DialogState, value: ProviderFormValue) {
  const rawObj =
    dialog?.entry?.raw && typeof dialog.entry.raw === "object"
      ? (dialog.entry.raw as Record<string, unknown>)
      : {};
  let next: Record<string, unknown>;
  if (engine === "claude" || engine === "codex") {
    // The claude/codex dialogs own env/settingsConfig outright (JSON and
    // TOML editors); unknown top-level keys (source, customModels, …)
    // survive.
    next = { ...rawObj };
    for (const key of ["name", "remark", "baseUrl", "apiKey", "model", "settingsConfig", "env"]) {
      delete next[key];
    }
  } else {
    // stripConventionEnv keeps unknown fields (source, customModels, …), so
    // editing a cc-switch-imported channel preserves its origin marker.
    next = dialog?.entry ? stripConventionEnv(engine, rawObj) : {};
  }
  if (value.models === undefined) delete next.models;
  else next.models = value.models;
  const put = (key: string, val: string) => {
    const trimmed = val.trim();
    if (trimmed) next[key] = trimmed;
  };
  put("name", value.name);
  put("remark", value.remark);
  put("baseUrl", value.baseUrl);
  put("apiKey", value.apiKey);
  if (engine === "claude") {
    // The JSON editor is the source of truth for env; the flat `model`
    // field is migrated into it (ANTHROPIC_MODEL) at dialog open.
    const parsed: unknown = JSON.parse(value.settingsJson || "{}");
    if (parsed && typeof parsed === "object" && Object.keys(parsed).length > 0) {
      next.settingsConfig = parsed;
    }
  } else if (engine === "codex") {
    put("model", value.model);
    // The TOML/auth editors own settingsConfig.config/auth; other keys a
    // cc-switch import may have added survive.
    const sc: Record<string, unknown> = {};
    const prevSc = rawObj.settingsConfig;
    if (prevSc && typeof prevSc === "object") {
      for (const [k, v] of Object.entries(prevSc)) {
        if (k !== "config" && k !== "auth") sc[k] = v;
      }
    }
    if (value.configToml.trim()) sc.config = value.configToml.trim();
    if (value.authJson.trim()) sc.auth = JSON.parse(value.authJson);
    if (Object.keys(sc).length > 0) next.settingsConfig = sc;
  } else {
    delete next.model;
    put("model", value.model);
  }
  return next;
}

function useCliData(engine: EngineId) {
  const [config, setConfig] = useState<CliConfig | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [ccStatus, setCcStatus] = useState<CcSwitchStatus | null>(null);
  // Async callbacks retain their originating page, including across A → B → A.
  const page = useMemo(() => ({ engine, active: false, writing: false }), [engine]);
  useLayoutEffect(() => {
    page.active = true;
    setBusy(false);
    setError(null);
    setNotice(null);
    return () => { page.active = false; };
  }, [page]);

  useEffect(() => {
    let cancelled = false;
    ipc
      .getCliConfig()
      .then((c) => {
        if (!cancelled) setConfig(c);
      })
      .catch((e) => {
        if (!cancelled) setError(errorText(e));
      });
    ipc
      .checkCcSwitch()
      .then((s) => {
        if (!cancelled && s.installed) setCcStatus(s);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, []);

  // Mutations go through one funnel: run → tell the chat tree → re-read.
  // Re-reading after each write keeps the UI on the backend's persisted
  // state (map order, current) instead of drifting on optimistic copies.
  const mutate = useCallback(async <T,>(
    fn: () => Promise<T>,
    ownsError: () => boolean = () => true,
  ): Promise<T | undefined> => {
    if (!page.active || page.writing) return;
    page.writing = true;
    setError(null);
    setBusy(true);
    try {
      const result = await fn();
      notifyCliConfigChanged();
      if (!page.active) return;
      const latest = await ipc.getCliConfig();
      if (!page.active) return;
      setConfig(latest);
      return result;
    } catch (e) {
      if (page.active && ownsError()) setError(errorText(e));
      return undefined;
    } finally {
      page.writing = false;
      if (page.active) setBusy(false);
    }
  }, [page]);

  return { config, page, error, setError, notice, setNotice, busy, setBusy, ccStatus, setCcStatus, mutate };
}

type CliData = ReturnType<typeof useCliData>;

function useProviderActions({ page, mutate, setError }: CliData, currentId: string) {
  const { engine } = page;
  const [dialog, changeDialog] = useState<DialogState>(null);
  const [pendingDelete, setPendingDelete] = useState<ProviderEntry | null>(null);
  const edit = useRef(0);
  const setDialog = useCallback<CliConfigState["setDialog"]>((value) => {
    setError(null);
    edit.current++;
    changeDialog(value);
  }, [setError]);
  useLayoutEffect(() => {
    changeDialog(null);
    setPendingDelete(null);
  }, [page]);

  const activate = (id: string) => {
    if (id === currentId) return;
    void mutate(async () => {
      await ipc.setCurrentProvider(engine, id);
      await useChatStore.getState().applyDefaultProvider(engine, id, currentId);
    });
  };

  const saveProvider = (value: ProviderFormValue) => {
    if (!dialog) return;
    const token = edit.current;
    const ownsDialog = () => token === edit.current;
    void mutate(async () => {
      const id = dialog.entry?.id ?? newId();
      await ipc.upsertProvider(engine, id, providerPayload(engine, dialog, value));
      if (page.active && ownsDialog()) changeDialog(null);
    }, ownsDialog);
  };

  const confirmDelete = () => {
    if (!pendingDelete) return;
    const id = pendingDelete.id;
    setPendingDelete(null);
    void mutate(async () => {
      await ipc.deleteProvider(engine, id);
      if (id === currentId) {
        const updated = await ipc.getCliConfig();
        const nextId = updated[engine]?.current || PSEUDO_LOCAL;
        await useChatStore.getState().applyDefaultProvider(engine, nextId, currentId);
      }
    });
  };

  return { dialog, setDialog, pendingDelete, setPendingDelete, activate, saveProvider, confirmDelete };
}

function useCcSwitchActions({ page, mutate, ccStatus, setCcStatus, setNotice, setError }: CliData) {
  const { t } = useTranslation();
  const { engine } = page;
  const selection = useRef(0);
  /** Shared import→notice funnel. `target` is an engine id or "all" (banner).
   *  setState happens in the handler, not inside the `mutate` callback (React
   *  treats updater-style callbacks as pure and may invoke them twice). */
  const syncCcSwitch = async (target: string) => {
    const r = await mutate(() => ipc.importCcSwitch(target));
    if (!r) return;
    setCcStatus((s) => (s ? { ...s, changed: false } : s));
    setNotice(
      t("settings.cliSynced", {
        added: r.added,
        updated: r.updated,
        removed: r.removed,
      }),
    );
  };

  const importCcSwitchFile = async () => {
    const token = ++selection.current;
    try {
      const path = await pickFile(t("settings.cliImportFile"), [
        { name: "cc-switch", extensions: ["db", "json"] },
      ]);
      if (!path || !page.active || token !== selection.current) return;
      const result = await mutate(() => ipc.importCcSwitchFromPath(path, engine));
      if (result && page.active) setNotice(t("settings.cliSynced", { ...result }));
    } catch (error) {
      if (page.active && token === selection.current) setError(errorText(error));
    }
  };

  const dismissCcSwitch = () => {
    if (!ccStatus) return;
    void ipc.dismissCcSwitch(ccStatus.hash).catch(() => {});
    setCcStatus({ ...ccStatus, changed: false });
  };

  return { syncCcSwitch, importCcSwitchFile, dismissCcSwitch };
}

function useOfficialEditor({ page, setBusy }: CliData) {
  const [officialEditing, changeEditing] = useState(false);
  const edit = useRef(0);
  const setOfficialEditing = useCallback<CliConfigState["setOfficialEditing"]>((value) => {
    edit.current++;
    changeEditing(value);
  }, []);
  useLayoutEffect(() => { setOfficialEditing(false); }, [page, setOfficialEditing]);

  const saveOfficialConfig = useCallback(
    async (files: OfficialConfigDraft[], confirmedPaths: string[]): Promise<string | null> => {
      if (!page.active || page.writing) return null;
      page.writing = true;
      const token = edit.current;
      setBusy(true);
      try {
        await ipc.officialConfigWrite(page.engine, files, confirmedPaths);
        notifyCliConfigChanged();
        if (page.active && token === edit.current) setOfficialEditing(false);
        return null;
      } catch (e) {
        return errorText(e);
      } finally {
        page.writing = false;
        if (page.active) setBusy(false);
      }
    },
    [page, setBusy, setOfficialEditing],
  );
  return { officialEditing, setOfficialEditing, saveOfficialConfig };
}

/**
 * State + mutation funnel for CliConfigSection.
 *
 * Semantics (single source of truth is the backend's single `current`):
 *   - Each row carries a Switch showing whether it is current; flipping a
 *     switch on makes that channel current (single-select, radio-style).
 *     Flipping the current custom channel off falls back to 官方配置; the
 *     官方配置 switch can only be turned on, never off.
 *   - 停用 is a per-CLI state (the enable switch), not a channel row.
 *   - 官方配置 is the built-in fallback (the CLI's own config file) and
 *     sits directly below the enable switch, inside the disabled-overlay
 *     wrapper.
 */
export function useCliConfig(engine: EngineId): CliConfigState {
  const { t } = useTranslation();
  const data = useCliData(engine);
  const { config, busy, error, notice, ccStatus, mutate } = data;
  const section = config?.[engine];
  // Unset current uses the CLI's own configuration without a channel overlay.
  const currentId = section?.current || PSEUDO_LOCAL;
  const enabled = currentId !== PSEUDO_DISABLED;
  const entries = useMemo(() => providerEntries(engine, section), [engine, section]);

  const providers = useProviderActions(data, currentId);
  const official = useOfficialEditor(data);
  const imports = useCcSwitchActions(data);
  return {
    t, engine, config, busy, error, notice, ccStatus, mutate,
    currentId, enabled, entries, officialActive: currentId === PSEUDO_LOCAL,
    ...providers,
    ...official,
    ...imports,
  };
}

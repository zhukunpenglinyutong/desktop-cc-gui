/**
 * pi/omp「供应商认证」区块 — ported from the reference desktop-cc-gui's
 * PiProviderAuthSection.tsx, generalized over the pi family (pi + omp) and
 * restyled onto this repo's settings rows (no custom CSS).
 *
 * - 订阅授权 group (PiFamilyOauthSection): OAuth status + CLI-owned login/logout
 *   flows in the built-in terminal.
 * - API Key group (PiFamilyApiKeySection): search / featured-vs-all /
 *   three-state rows / inline key editor / delete with confirmation. Keys
 *   never round-trip to the frontend — list carries only a masked display
 *   string.
 * - 自定义供应商 group (PiFamilyCustomSection): raw-text editor over
 *   models.json (pi) / models.yml (omp) with loose backend validation.
 *
 * State is component-local: refresh on mount and after writes. No focus
 * refresh: the read touches the CLI's credential store, so it only happens
 * when the user opens this page (a terminal OAuth login navigates away, and
 * coming back remounts). Not mounted while the engine is disabled.
 * After every write `notifyCliConfigChanged()` re-probes the chat model
 * catalogs — the CLIs filter available models by stored credentials.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router-dom";
import { ConfirmDialog } from "@/components/dialogs";
import {
  ipc,
  type PiFamilyAuthListResult,
  type PiFamilyAuthProviderSnapshot,
  type PiFamilyCustomProviderSummary,
  type PiFamilyModelsConfigReadResult,
} from "@/lib/ipc";
import {
  PI_FAMILY_APIKEY_PROVIDERS,
  PI_FAMILY_OAUTH_PROVIDERS,
  type PiFamilyAuthUiProvider,
  type PiFamilyOauthProvider,
} from "./piFamilyAuthCatalog";
import { PiFamilyApiKeySection } from "./PiFamilyApiKeySection";
import {
  PiFamilyCustomSection,
  type CustomProviderField,
} from "./PiFamilyCustomSection";
import {
  extractProviderBlock,
  removeProviderBlock,
  replaceProviderBlock,
  setProviderField,
} from "./piFamilyModelsBlocks";
import {
  confirmPiFamilyLogouts,
  launchPiFamilyLogin,
  launchPiFamilyLogout,
  notePiFamilyLogout,
} from "./piFamilyLogin";
import { PiFamilyOauthSection } from "./PiFamilyOauthSection";
import { notifyCliConfigChanged } from "./providers";

interface PiFamilyAuthProps {
  engine: "pi" | "omp";
  /** Bump to open the 自定义供应商 editor from the 官方配置 row's 编辑
   *  entry (pi/omp official files are never cc-gui-managed, so no gate). */
  openCustomEditorSignal?: number;
}

function useSnapshots(engine: PiFamilyAuthProps["engine"]) {
  const [snapshot, setSnapshot] = useState<PiFamilyAuthListResult | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [modelsConfig, setModelsConfig] = useState<PiFamilyModelsConfigReadResult | null>(null);
  const mounted = useRef(false);
  const sequence = useRef(0);

  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      sequence.current++;
    };
  }, []);

  const refresh = useCallback(async () => {
    // A write can finish after the user has left the page.
    if (!mounted.current) return;
    const token = ++sequence.current;
    try {
      const [authResult, modelsResult] = await Promise.all([
        ipc.piFamilyAuthList(engine),
        ipc.piFamilyModelsConfigRead(engine),
      ]);
      if (token !== sequence.current) return;
      if (confirmPiFamilyLogouts(engine, authResult.oauthProviders)) notifyCliConfigChanged();
      setSnapshot(authResult);
      setModelsConfig(modelsResult);
      setLoadError(null);
    } catch (error) {
      if (token !== sequence.current) return;
      setLoadError(String(error));
    }
  }, [engine]);

  // Reads the CLI's credential store: only on mount (the user opened this
  // page) and after this section's own writes — never on window focus. A
  // terminal OAuth login navigates away first, so returning to the page
  // remounts and re-reads.
  useEffect(() => {
    void refresh();
  }, [refresh]);

  function invalidateModels() {
    ++sequence.current;
    setModelsConfig(null);
  }

  return { engine, mounted, snapshot, loadError, modelsConfig, refresh, invalidateModels };
}

type Snapshots = ReturnType<typeof useSnapshots>;

function OAuthPanel({ data }: { data: Snapshots }) {
  const { engine, mounted, snapshot } = data;
  const { t } = useTranslation();
  const navigate = useNavigate();
  const [logoutTarget, setLogoutTarget] = useState<PiFamilyOauthProvider | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const oauthProviders = PI_FAMILY_OAUTH_PROVIDERS[engine];
  const oauthActive = useMemo(() => new Set(snapshot?.oauthProviders ?? []), [snapshot]);

  // The CLI owns the interactive OAuth flow: close the settings overlay so
  // the user sees the terminal the login runs in.
  const handleLaunchLogin = useCallback(
    (provider: PiFamilyOauthProvider) => {
      void launchPiFamilyLogin(engine, provider.loginArg).then((launched) => {
        if (!mounted.current) return;
        if (launched) {
          navigate("/");
        } else {
          setNotice(t("settings.piAuthLoginNoWorkspace"));
        }
      });
    },
    [engine, mounted, navigate, t],
  );

  const handleConfirmLogout = useCallback(async () => {
    if (!logoutTarget) return;
    const providerId = logoutTarget.statusIds.find((id) => oauthActive.has(id));
    setLogoutTarget(null);
    if (!providerId) return;
    try {
      const launched = await launchPiFamilyLogout(engine, providerId);
      if (launched) {
        notePiFamilyLogout(engine, logoutTarget.statusIds);
        if (mounted.current) navigate("/");
      } else setNotice(t("settings.piAuthLogoutNoWorkspace"));
    } catch (error) {
      setNotice(String(error));
    }
  }, [engine, mounted, logoutTarget, navigate, oauthActive, t]);

  return (
    <>
      {notice && (
        <p role="status" className="text-body-regular text-text-secondary">
          {notice}
        </p>
      )}

      {/* ── 订阅授权 (read-only + terminal hand-off) ── */}
      <PiFamilyOauthSection
        engine={engine}
        providers={oauthProviders}
        oauthActive={oauthActive}
        onLaunchLogin={handleLaunchLogin}
        onLaunchLogout={setLogoutTarget}
      />
      {logoutTarget && (
        <ConfirmDialog
          danger
          confirmLabel={t(engine === "pi" ? "settings.piAuthGoToLogout" : "settings.piAuthLogout")}
          message={t(engine === "pi" ? "settings.piAuthGoToLogoutConfirm" : "settings.piAuthLogoutConfirm", { name: logoutTarget.name })}
          onConfirm={() => void handleConfirmLogout()}
          onCancel={() => setLogoutTarget(null)}
        />
      )}
    </>
  );
}

function useKeyFilters(snapshot: Snapshots["snapshot"]) {
  const [query, setQuery] = useState("");
  const [showAll, setShowAll] = useState(false);
  const byId = useMemo(() => {
    const map = new Map<string, PiFamilyAuthProviderSnapshot>();
    for (const item of snapshot?.providers ?? []) {
      map.set(item.id, item);
    }
    return map;
  }, [snapshot]);

  const visibleProviders = useMemo(() => {
    const normalized = query.trim().toLowerCase();
    return PI_FAMILY_APIKEY_PROVIDERS.filter((provider) => {
      if (!showAll && !provider.featured && !normalized) {
        return false;
      }
      if (!normalized) {
        return true;
      }
      const envVar = byId.get(provider.id)?.envVar ?? "";
      return (
        provider.name.toLowerCase().includes(normalized) ||
        provider.id.includes(normalized) ||
        envVar.toLowerCase().includes(normalized)
      );
    });
  }, [query, showAll, byId]);

  const toggleShowAll = useCallback(() => setShowAll((value) => !value), []);
  return { query, setQuery, showAll, toggleShowAll, visibleProviders, byId };
}

function useCredentialActions({ engine, refresh }: Snapshots) {
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftKey, setDraftKey] = useState("");
  const [draftVisible, setDraftVisible] = useState(false);
  const [saving, setSaving] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<PiFamilyAuthUiProvider | null>(null);
  const writing = useRef(false);

  const closeEditor = useCallback(() => {
    setEditingId(null);
    setDraftKey("");
    setDraftVisible(false);
    setActionError(null);
  }, []);

  const openEditor = useCallback(
    (id: string) => {
      if (editingId === id) {
        closeEditor();
        return;
      }
      setEditingId(id);
      setDraftKey("");
      setDraftVisible(false);
      setActionError(null);
    },
    [editingId, closeEditor],
  );

  async function writeCredential(write: () => Promise<unknown>, success: () => void) {
    if (writing.current) return;
    writing.current = true;
    setSaving(true);
    setActionError(null);
    try {
      await write();
      notifyCliConfigChanged();
      success();
      await refresh();
    } catch (error) {
      // Pi's OAUTH_MANAGED error includes the provider and CLI logout command.
      setActionError(String(error));
    } finally {
      setDeleteTarget(null);
      setSaving(false);
      writing.current = false;
    }
  }

  function handleSave(provider: PiFamilyAuthUiProvider) {
    const key = draftKey.trim();
    if (!key) return closeEditor();
    return writeCredential(() => ipc.piFamilyAuthSetApiKey(engine, provider.id, key), closeEditor);
  }

  function handleDelete() {
    if (!deleteTarget) return;
    return writeCredential(
      () => ipc.piFamilyAuthDeleteCredential(engine, deleteTarget.id),
      () => {
        if (editingId === deleteTarget.id) closeEditor();
        setDeleteTarget(null);
      },
    );
  }

  const toggleDraftVisible = useCallback(() => setDraftVisible((visible) => !visible), []);
  return {
    editingId, openEditor, closeEditor, deleteTarget, setDeleteTarget, handleDelete,
    draftKey, setDraftKey, draftVisible, toggleDraftVisible, saving, actionError, handleSave,
  };
}

function ApiKeyPanel({ data }: { data: Snapshots }) {
  const { t } = useTranslation();
  const { snapshot, loadError } = data;
  const storePath = snapshot?.store.path ?? "";
  const { query, setQuery, showAll, toggleShowAll, visibleProviders, byId } = useKeyFilters(snapshot);
  const {
    editingId, openEditor, closeEditor, deleteTarget, setDeleteTarget, handleDelete,
    draftKey, setDraftKey, draftVisible, toggleDraftVisible, saving, actionError, handleSave,
  } = useCredentialActions(data);

  // Search and collapse can both hide a row. Never retain a revealed key offscreen.
  if (editingId && !visibleProviders.some((item) => item.id === editingId)) closeEditor();

  return (
    <>
      {/* ── API Key ── */}
      <PiFamilyApiKeySection
        loadError={loadError}
        storePath={storePath}
        query={query}
        onQueryChange={setQuery}
        showAll={showAll}
        onToggleShowAll={toggleShowAll}
        totalCount={PI_FAMILY_APIKEY_PROVIDERS.length}
        providers={visibleProviders}
        byId={byId}
        editingId={editingId}
        onOpenEditor={openEditor}
        onDelete={setDeleteTarget}
        draftKey={draftKey}
        onDraftKeyChange={setDraftKey}
        draftVisible={draftVisible}
        onToggleDraftVisible={toggleDraftVisible}
        saving={saving}
        actionError={actionError}
        onSave={(provider) => void handleSave(provider)}
        onCloseEditor={closeEditor}
      />
      {deleteTarget && (
        <ConfirmDialog
          danger
          message={t("settings.piAuthDeleteConfirm", { name: deleteTarget.name })}
          onConfirm={() => void handleDelete()}
          onCancel={() => setDeleteTarget(null)}
        />
      )}
    </>
  );
}

type ModelEditor =
  | { kind: "file"; text: string }
  | { kind: "provider"; id: string; text: string }
  | { kind: "field"; id: string; field: CustomProviderField; text: string };

function useModelEditor(config: Snapshots["modelsConfig"], signal: number, saving: boolean) {
  const { t } = useTranslation();
  const [editor, setEditor] = useState<ModelEditor | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [previousSignal, setPreviousSignal] = useState(signal);
  const [requested, setRequested] = useState(false);

  function open(next: ModelEditor | null, message: string | null = null) {
    setEditor(next);
    setError(message);
  }

  function openFile(message?: string) {
    if (!config) return;
    const text = config.text?.trim() ? config.text : config.template;
    open({ kind: "file", text }, message);
  }

  // An edit request may arrive before the initial read. Only consume it
  // once we can seed a draft from the correct file, never from a placeholder.
  if (config && !saving && (requested || signal !== previousSignal)) {
    setPreviousSignal(signal);
    setRequested(false);
    openFile();
  }

  function toggleFile() {
    if (saving) return;
    if (!config) return setRequested(true);
    if (editor?.kind === "file") return open(null);
    openFile();
  }

  function openProvider(id: string) {
    if (editor?.kind === "provider" && editor.id === id) return open(null);
    if (!config) return;
    const block = extractProviderBlock(config.text ?? "", config.file.format, id);
    if (!block) return openFile(t("settings.piAuthCustomEditNotFound", { id }));
    open({ kind: "provider", id, text: block.text });
  }

  function openField(id: string, field: CustomProviderField) {
    if (editor?.kind === "field" && editor.id === id && editor.field === field) return open(null);
    const provider = config?.providers.find((item) => item.id === id);
    if (!provider) return;
    const text = field === "baseUrl" ? (provider.baseUrl ?? "") : provider.id;
    open({ kind: "field", id, field, text });
  }

  function change(text: string) {
    if (editor && !saving) setEditor({ ...editor, text });
  }

  function close() {
    open(null);
  }

  return { editor, change, error, setError, openProvider, openField, toggleFile, close };
}

function editField(
  config: PiFamilyModelsConfigReadResult,
  editor: Extract<ModelEditor, { kind: "field" }>,
  t: TFunction,
): string {
  const { id, field } = editor;
  const value = editor.text.trim();
  if (!value) {
    throw new Error(t(field === "id" ? "settings.piAuthCustomFieldEmptyId" : "settings.piAuthCustomFieldEmptyUrl"));
  }
  if (field === "id" && config.providers.some((item) => item.id !== id && item.id === value)) {
    throw new Error(t("settings.piAuthCustomFieldDuplicateId", { id: value }));
  }
  const next = setProviderField(config.text ?? "", config.file.format, id, field, value);
  if (!next) throw new Error(t("settings.piAuthCustomEditNotFound", { id }));
  return next;
}

function editProvider(
  config: PiFamilyModelsConfigReadResult,
  editor: Extract<ModelEditor, { kind: "provider" }> | { kind: "delete"; id: string },
  t: TFunction,
): string {
  const { id } = editor;
  const format = config.file.format;
  const text = config.text ?? "";
  const block = extractProviderBlock(text, format, id);
  if (!block) throw new Error(t("settings.piAuthCustomEditNotFound", { id }));
  if (editor.kind === "delete") return removeProviderBlock(text, block, format);
  const next = replaceProviderBlock(text, block, editor.text);
  if (!extractProviderBlock(next, format, id)) {
    throw new Error(t("settings.piAuthCustomEditProviderMissing", { id }));
  }
  return next;
}

function useModelActions(data: Snapshots, signal: number) {
  const { engine, refresh, modelsConfig } = data;
  const { t } = useTranslation();
  const [saving, setSaving] = useState(false);
  const writing = useRef(false);
  const [deleteTarget, setDeleteTarget] = useState<PiFamilyCustomProviderSummary | null>(null);
  const draft = useModelEditor(modelsConfig, signal, saving);
  const { editor, close, setError } = draft;

  // All three editors and deletion write the same file. Keep one lock until
  // the snapshot for the next edit has been refreshed.
  async function commit(next: () => string, onSaved: () => void) {
    if (writing.current) return;
    writing.current = true;
    setSaving(true);
    setError(null);
    try {
      await ipc.piFamilyModelsConfigWrite(engine, next());
      // Subsequent edits rewrite the whole file. Never seed another draft
      // with pre-save bytes, even when the follow-up auth read fails.
      if (data.mounted.current) data.invalidateModels();
      notifyCliConfigChanged();
      onSaved();
      await refresh();
    } catch (error) {
      setError(error instanceof Error ? error.message : String(error));
    } finally {
      setDeleteTarget(null);
      setSaving(false);
      writing.current = false;
    }
  }

  function save() {
    if (!editor || !modelsConfig) return;
    if (editor.kind === "file") return commit(() => editor.text, close);
    if (editor.kind === "provider") return commit(() => editProvider(modelsConfig, editor, t), close);
    let text: string;
    try {
      text = editField(modelsConfig, editor, t);
    } catch (error) {
      setError(error instanceof Error ? error.message : String(error));
      return;
    }
    if (text === modelsConfig.text) return close();
    return commit(() => text, close);
  }

  function confirmDelete() {
    if (!deleteTarget || !modelsConfig) return;
    const { id } = deleteTarget;
    return commit(
      () => editProvider(modelsConfig, { kind: "delete", id }, t),
      () => {
        setDeleteTarget(null);
        if (editor && editor.kind !== "file" && editor.id === id) close();
      },
    );
  }

  return { draft, saving, save, deleteTarget, setDeleteTarget, confirmDelete };
}

function CustomPanel({ data, signal }: { data: Snapshots; signal: number }) {
  const { t } = useTranslation();
  const { modelsConfig } = data;
  const { draft, save, saving, deleteTarget, setDeleteTarget, confirmDelete } = useModelActions(data, signal);
  const { editor, error, change, close } = draft;
  const [customQuery, setCustomQuery] = useState("");
  const visibleCustomProviders = useMemo(() => {
    const normalized = customQuery.trim().toLowerCase();
    const providers = modelsConfig?.providers ?? [];
    if (!normalized) {
      return providers;
    }
    return providers.filter((provider) =>
      [provider.id, provider.name ?? "", provider.baseUrl ?? "", provider.api ?? ""]
        .some((value) => value.toLowerCase().includes(normalized)),
    );
  }, [customQuery, modelsConfig]);

  return (
    <>
      <PiFamilyCustomSection
        modelsConfig={modelsConfig}
        editorOpen={editor?.kind === "file"}
        draft={editor?.kind === "file" ? editor.text : ""}
        saving={saving}
        error={editor?.kind === "file" ? error : null}
        onToggleEditor={draft.toggleFile}
        onDraftChange={change}
        onSave={save}
        query={customQuery}
        onQueryChange={setCustomQuery}
        providers={visibleCustomProviders}
        editingProviderId={editor?.kind === "provider" ? editor.id : null}
        providerDraft={editor?.kind === "provider" ? editor.text : ""}
        providerSaving={saving}
        providerError={!editor || editor.kind === "provider" ? error : null}
        onOpenProviderEditor={draft.openProvider}
        onProviderDraftChange={change}
        onProviderSave={save}
        onCloseProviderEditor={close}
        onDeleteProvider={setDeleteTarget}
        editingField={editor?.kind === "field" ? editor : null}
        fieldDraft={editor?.kind === "field" ? editor.text : ""}
        fieldError={editor?.kind === "field" ? error : null}
        onOpenFieldEditor={draft.openField}
        onFieldDraftChange={change}
        onFieldSave={save}
        onCloseFieldEditor={close}
      />
      {deleteTarget && (
        <ConfirmDialog
          danger
          message={t("settings.piAuthCustomDeleteConfirm", {
            name: deleteTarget.name ?? deleteTarget.id,
          })}
          onConfirm={() => void confirmDelete()}
          onCancel={() => setDeleteTarget(null)}
        />
      )}
    </>
  );
}

function PiAuthPage({ engine, openCustomEditorSignal }: PiFamilyAuthProps) {
  const data = useSnapshots(engine);
  return (
    <div className="flex w-full flex-col gap-6" data-testid="pi-family-auth-section">
      <OAuthPanel data={data} />
      <ApiKeyPanel data={data} />
      <CustomPanel data={data} signal={openCustomEditorSignal ?? 0} />
    </div>
  );
}

export function PiFamilyAuthSection(props: PiFamilyAuthProps) {
  return <PiAuthPage key={props.engine} {...props} />;
}

/**
 * 引擎设置 rows under the enable switch, one SettingsCard with
 * hairline-separated rows:
 *   官方配置 — the CLI's own config files: 使用 (radio-style switch) + 编辑
 *     (claude/codex/kimi/grok/agy open the multi-file editor; pi/omp hand
 *     off to their models.json/models.yml editor;
 *     dsh has no native config file and hides the row).
 *   自定义 CLI 路径 — AppSettings.<engine>Bin override (dsh keeps its own
 *     picker inside DshHostSection). Codex displays the effective executable
 *     separately from its config home and never saves auto-detected paths.
 *   自定义配置目录 — AppSettings.codexHome (Codex only; other engines keep
 *     their implicit ~/.<engine> homes).
 *   自定义模型 — AppSettings.customModels[engine] list, merged into the chat
 *     model picker by use-engine-models.
 *
 * The official row's state lives in useCliConfig; the bin/models rows use
 * the local read-modify-write AppSettings funnel below (same discipline as
 * useDshSettings: patch onto a fresh read, never persist a stale snapshot).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import X from "lucide-react/dist/esm/icons/x";
import { Button } from "@/components/base/buttons/button";
import { Input } from "@/components/base/input/input";
import { Switch } from "@/components/base/switch/switch";
import { InfoTip } from "@/components/base/tooltip/tooltip";
import { SettingsCard, useSettingsAnchorFlash } from "@/components/application/settings/settings-rows";
import { ModalShell } from "@/components/dialogs";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import type { AppSettings } from "@/lib/ipc";
import { isWeb, pickDirectory, pickFile } from "@/lib/platform";
import { cx } from "@/utils/cx";
import { Badge, ChannelAvatar, ROW } from "./CliChannelRow";
import { notifyCliConfigChanged, PSEUDO_LOCAL, type EngineId } from "./providers";
import { refreshCodexPath, useCachedCliStatus } from "./useCliVersionStatus";
import type { CliConfigState } from "./useCliConfig";
import { persistSettings, readEditorSettings } from "./settings-write";
import { cliCardLayout } from "./settings-catalog";
import { useWorkspaceExtensionSetting } from "./useWorkspaceExtensionSetting";

type SettingsChange = Parameters<typeof persistSettings>[0];
type EngineEditor = ReturnType<typeof useEngineAppSettings>;

function useEngineAppSettings() {
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [loadError, setLoadError] = useState("");
  useEffect(() => {
    let cancelled = false;
    void readEditorSettings().then(
      (current) => { if (!cancelled) setSettings(current); },
      (error) => { if (!cancelled) setLoadError(String(error)); },
    );
    return () => { cancelled = true; };
  }, []);

  const save = useCallback(async (change: SettingsChange): Promise<string | null> => {
    const result = await persistSettings(change);
    if (!result.ok) return String(result.error);
    setSettings(result.settings);
    setLoadError("");
    return null;
  }, []);
  return { settings, loadError, save };
}

function RowShell({
  title,
  desc,
  loadError,
  onClick,
  anchor,
  children,
}: {
  title: React.ReactNode;
  desc?: string;
  loadError?: string;
  onClick?: () => void;
  /** Settings-search anchor for this row (see `settings-search.ts`). */
  anchor?: string;
  children?: React.ReactNode;
}) {
  const interactive = Boolean(onClick);
  const flashing = useSettingsAnchorFlash(anchor);
  return (
    <div
      data-setting-anchor={anchor}
      role={interactive ? "button" : undefined}
      tabIndex={interactive ? 0 : undefined}
      className={cx(
        ROW,
        interactive && "cursor-pointer",
        flashing && "rounded-2lg ring-2 ring-inset ring-border-focus-ring",
      )}
      onClick={onClick}
      onKeyDown={(e) => {
        if (!interactive || e.target !== e.currentTarget) return;
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onClick?.();
        }
      }}
    >
      <div className="flex min-w-0 flex-1 flex-col">
        <p className="flex items-center gap-1.5 text-body-regular text-text-primary">{title}</p>
        {loadError ? (
          <p role="alert" className="text-body-2-regular text-text-error-primary">{loadError}</p>
        ) : desc && (
          <p className="truncate text-body-2-regular text-text-secondary" title={desc}>{desc}</p>
        )}
      </div>
      {children}
    </div>
  );
}

function RowChevron({ label }: { label: string }) {
  return (
    <span
      aria-label={label}
      className="flex size-7 shrink-0 items-center justify-center rounded-lg text-foreground-icon-secondary"
    >
      <ChevronRight className="size-4" aria-hidden />
    </span>
  );
}

// ── 官方配置 ────────────────────────────────────────────────────────────────

function OfficialRow({
  cli,
  onEdit,
}: {
  cli: CliConfigState;
  /** pi/omp: open the models.json/models.yml editor in the auth section. */
  onEdit: () => void;
}) {
  const { t, engine, officialActive, busy, activate } = cli;
  // Official files stay live regardless of which in-app channel is the
  // engine default, so the editor is never gated on 官方配置 being current.
  const editButton = (!isWeb || engine === "pi" || engine === "omp") && (
    <Button
      variant="secondary"
      size="small"
      disabled={busy || !cli.enabled}
      onClick={onEdit}
    >
      {t("settings.cliEdit")}
    </Button>
  );
  return (
    <RowShell
      anchor="cliOfficial"
      title={
        <>
          <ChannelAvatar fallbackEngine={engine} />
          <span className="truncate">{t("settings.cliOfficial")}</span>
          <Badge>{t("settings.cliBuiltin")}</Badge>
        </>
      }
      desc={t("settings.cliOfficialDesc")}
      onClick={() => !busy && activate(PSEUDO_LOCAL)}
    >
      <span onClick={(e) => e.stopPropagation()} className="flex items-center gap-2">
        {editButton}
        <Switch
          size="sm"
          aria-label={t("settings.cliOfficial")}
          isSelected={officialActive}
          onChange={(on) => {
            if (on) activate(PSEUDO_LOCAL);
          }}
          isDisabled={busy}
        />
      </span>
    </RowShell>
  );
}

// The three editors share one settings snapshot per card. Write functions
// always receive the latest settings *inside* the per-window edit queue.
interface EditorProps {
  save: EngineEditor["save"];
  onClose: () => void;
}

function EditorDialog({
  save, onClose, label, title = label, description, error, setError,
  change, clear, afterSave, children,
}: EditorProps & {
  label: string;
  title?: string;
  description: string;
  error: string;
  setError: (error: string) => void;
  change: SettingsChange | null;
  clear?: SettingsChange;
  afterSave: () => void;
  children: React.ReactNode;
}) {
  const { t } = useTranslation();
  const [saving, setSaving] = useState(false);
  const writing = useRef(false);

  const commit = async (edit: SettingsChange | null) => {
    if (!edit || writing.current) return;
    writing.current = true;
    setSaving(true);
    try {
      const failed = await save(edit);
      if (failed) return setError(failed);
      afterSave();
      onClose();
    } finally {
      writing.current = false;
      setSaving(false);
    }
  };

  return (
    <ModalShell onClose={onClose} label={label} className="w-[480px] max-w-[calc(100vw-32px)] p-6">
      <p className="text-title-3-medium text-text-primary">{title}</p>
      <p className="mt-1.5 text-body-2-regular text-text-secondary">{description}</p>
      {children}
      {error && <p className="mt-2 text-body-2-regular text-text-error-primary">{error}</p>}
      <div className="mt-5 flex justify-end gap-2">
        {clear && (
          <Button variant="secondary" size="small" disabled={saving} onClick={() => void commit(clear)}>
            {t("settings.cliCustomPathClear")}
          </Button>
        )}
        <Button variant="secondary" size="small" onClick={onClose}>
          {t("common.cancel")}
        </Button>
        <Button size="small" disabled={saving || !change} onClick={() => void commit(change)}>
          {t("common.confirm")}
        </Button>
      </div>
    </ModalShell>
  );
}

// ── Executable overrides and Codex configuration home ──────────────────────

type PathField = NonNullable<ReturnType<typeof cliCardLayout>["bin"]> | "codexHome";

function PathRow({ engine, field, editor }: {
  engine: EngineId;
  field: PathField;
  editor: EngineEditor;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const { settings, loadError, save } = editor;
  const current = settings?.[field] ?? null;
  const status = useCachedCliStatus(engine);
  const home = field === "codexHome";
  const name = CLI_DISPLAY_NAMES[engine];
  const label = t(home ? "settings.cliCustomHome" : "settings.cliCustomPath", { name });
  const description = t(home ? "settings.cliCustomHomeDesc" : "settings.cliCustomPathDesc");
  const placeholder = t(home ? "settings.cliCustomHomeUnset" : "settings.cliCustomPathUnset");

  // An auto-detected executable is display-only and never seeds the draft.
  const path = home ? current : status?.executablePath ?? current;
  const display = !home && status?.bundled && path
    ? t("settings.cliDesktopPath", { path })
    : path ?? placeholder;

  return (
    <>
      <RowShell
        anchor={home ? "cliHomePath" : "cliBinPath"}
        title={
          <>
            <span className="truncate">{label}</span>
            <InfoTip label={description} />
          </>
        }
        desc={display}
        loadError={loadError}
        onClick={settings ? () => setOpen(true) : undefined}
      >
        <RowChevron label={label} />
      </RowShell>
      {open && (
        <PathDialog
          field={field}
          label={label}
          description={description}
          placeholder={placeholder}
          current={current}
          save={save}
          onClose={() => setOpen(false)}
        />
      )}
    </>
  );
}

function PathDialog({ field, label, description, placeholder, current, save, onClose }: EditorProps & {
  field: PathField;
  label: string;
  description: string;
  placeholder: string;
  current: string | null;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(current ?? "");
  const [error, setError] = useState("");
  const home = field === "codexHome";
  const path = draft.trim();
  const choose = async () => {
    const selected = await (home ? pickDirectory(label) : pickFile(label, []));
    if (selected) setDraft(selected);
  };

  return (
    <EditorDialog
      label={label}
      description={description}
      save={save}
      onClose={onClose}
      error={error}
      setError={setError}
      change={path && path !== current ? () => ({ [field]: path }) : null}
      clear={current ? () => ({ [field]: null }) : undefined}
      afterSave={() => {
        // update_app_settings already starts a scan on codexHome changes.
        if (field === "codexBin" || home) {
          notifyCliConfigChanged();
          if (!isWeb) void refreshCodexPath();
        }
      }}
    >
      <div className="mt-5 flex items-end gap-2">
        <div className="min-w-0 flex-1">
          <Input size="small" aria-label={label} placeholder={placeholder} value={draft} onChange={setDraft} />
        </div>
        <Button variant="secondary" size="small" onClick={() => void choose()}>
          {t(home ? "settings.cliCustomHomeChoose" : "settings.cliCustomPathChoose")}
        </Button>
      </div>
    </EditorDialog>
  );
}

// ── 自定义模型 ──────────────────────────────────────────────────────────────

function CustomModelsRow({ engine, editor }: { engine: EngineId; editor: EngineEditor }) {
  const { t } = useTranslation();
  const { settings, save, loadError } = editor;
  const [open, setOpen] = useState(false);
  const models = settings?.customModels?.[engine] ?? [];
  return (
    <>
      <RowShell
        anchor="cliCustomModels"
        title={<span className="truncate">{t("settings.cliCustomModels")}</span>}
        desc={t("settings.cliCustomModelsDesc")}
        loadError={loadError}
        onClick={settings ? () => setOpen(true) : undefined}
      >
        {models.length > 0 && (
          <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-background-tertiary-default text-[11px] font-medium text-text-secondary">
            {models.length}
          </span>
        )}
        <RowChevron label={t("settings.cliCustomModels")} />
      </RowShell>
      {open && (
        <CustomModelsDialog
          engine={engine}
          models={models}
          save={save}
          onClose={() => setOpen(false)}
        />
      )}
    </>
  );
}

function useCustomModelDraft(models: string[]) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(models);
  const [newModel, setNewModel] = useState("");
  const [error, setError] = useState("");

  const add = () => {
    const id = newModel.trim();
    if (!id) return;
    if (draft.includes(id)) {
      setError(t("settings.cliCustomModelsDup"));
      return;
    }
    setError("");
    setDraft((list) => [...list, id]);
    setNewModel("");
  };

  const remove = (model: string) => {
    setDraft((list) => list.filter((item) => item !== model));
    setError("");
  };
  return { draft, newModel, setNewModel, error, setError, add, remove };
}

function CustomModelList({ editor }: { editor: ReturnType<typeof useCustomModelDraft> }) {
  const { t } = useTranslation();
  const { draft, newModel, setNewModel, setError, add, remove } = editor;
  return (
    <div className="mt-5 flex flex-col gap-2">
      {draft.length === 0 && (
        <p className="text-body-2-regular text-text-tertiary">
          {t("settings.cliCustomModelsEmpty")}
        </p>
      )}
      {draft.map((model) => (
        <div
          key={model}
          className="flex items-center gap-2 rounded-lg border border-border-button-default px-3 py-1.5"
        >
          <span className="min-w-0 flex-1 truncate font-mono text-body-2-regular text-text-primary">
            {model}
          </span>
          <button
            type="button"
            aria-label={t("settings.cliDelete")}
            onClick={() => remove(model)}
            className="flex size-6 shrink-0 items-center justify-center rounded-lg text-foreground-icon-secondary hover:bg-background-secondary-hover hover:text-foreground-icon-primary"
          >
            <X className="size-3.5" aria-hidden />
          </button>
        </div>
      ))}
      <div className="flex items-end gap-2">
        <div className="min-w-0 flex-1">
          <Input
            size="small"
            aria-label={t("settings.cliCustomModelsAdd")}
            placeholder={t("settings.cliCustomModelsPlaceholder")}
            value={newModel}
            onChange={(value) => {
              setNewModel(value);
              setError("");
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                e.preventDefault();
                add();
              }
            }}
          />
        </div>
        <Button variant="secondary" size="small" onClick={add} disabled={!newModel.trim()}>
          {t("settings.cliCustomModelsAdd")}
        </Button>
      </div>
    </div>
  );
}

function CustomModelsDialog({ engine, models, save, onClose }: EditorProps & {
  engine: EngineId;
  models: string[];
}) {
  const { t } = useTranslation();
  const editor = useCustomModelDraft(models);
  const label = t("settings.cliCustomModels");
  return (
    <EditorDialog
      label={label}
      title={`${label} · ${CLI_DISPLAY_NAMES[engine]}`}
      description={t("settings.cliCustomModelsDialogDesc")}
      save={save}
      onClose={onClose}
      error={editor.error}
      setError={editor.setError}
      change={(latest) => ({ customModels: { ...latest.customModels, [engine]: editor.draft } })}
      afterSave={notifyCliConfigChanged}
    >
      <CustomModelList editor={editor} />
    </EditorDialog>
  );
}

// ── OMP 工作区 .pi 扩展 ─────────────────────────────────────────────────────

function OmpWorkspaceExtensionsRow({ disabled }: { disabled: boolean }) {
  const { t } = useTranslation();
  const { value, saving, failed, save } = useWorkspaceExtensionSetting("omp");
  const error = value === null
    ? t("settings.cliWorkspaceExtensionsUnknown")
    : failed ? t("settings.cliWorkspaceExtensionsSaveFailed") : null;

  return (
    <RowShell
      anchor="cliWorkspaceExtensions"
      title={
        <>
          <span className="truncate">{t("settings.cliWorkspaceExtensions")}</span>
          <InfoTip label={t("settings.cliWorkspaceExtensionsTip.omp")} />
        </>
      }
      desc={t("settings.cliWorkspaceExtensionsDesc.omp")}
    >
      <div className="flex shrink-0 items-center gap-2">
        {value === undefined && <span className="text-caption-1-regular">{t("common.loading")}</span>}
        {error && (
          <span role="alert" className="max-w-48 text-caption-1-regular text-text-error-primary">
            {error}
          </span>
        )}
        <Switch
          size="sm"
          aria-label={t("settings.cliWorkspaceExtensions")}
          isSelected={value === true}
          isDisabled={disabled || saving || value == null}
          onChange={(next) => void save(next)}
        />
      </div>
    </RowShell>
  );
}

// ── Card ────────────────────────────────────────────────────────────────────

export function CliEngineSettingsCard({
  cli,
  onEditOfficial,
}: {
  cli: CliConfigState;
  /** pi/omp official edit: open the models config editor in the auth
   *  section below (their files are never cc-gui-managed). */
  onEditOfficial: () => void;
}) {
  const { engine } = cli;
  const layout = cliCardLayout(engine);
  const editor = useEngineAppSettings();
  return (
    <SettingsCard>
      {layout.official && <OfficialRow cli={cli} onEdit={onEditOfficial} />}
      {layout.bin && <PathRow engine={engine} field={layout.bin} editor={editor} />}
      {layout.home && <PathRow engine={engine} field="codexHome" editor={editor} />}
      <CustomModelsRow engine={engine} editor={editor} />
      {layout.workspaceExtensions && (
        <OmpWorkspaceExtensionsRow disabled={!cli.enabled || cli.busy} />
      )}
    </SettingsCard>
  );
}

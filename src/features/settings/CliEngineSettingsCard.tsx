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
import { ipc, type AppSettings } from "@/lib/ipc";
import { isWeb, pickDirectory, pickFile } from "@/lib/platform";
import { cx } from "@/utils/cx";
import { Badge, ChannelAvatar, ROW } from "./CliChannelRow";
import { notifyCliConfigChanged, PSEUDO_LOCAL, type EngineId } from "./providers";
import { refreshCodexPath, useCachedCliStatus } from "./useCliVersionStatus";
import type { CliConfigState } from "./useCliConfig";
import { queueSettingsEdit, readEditorSettings } from "./settings-write";
import { useWorkspaceExtensionSetting } from "./useWorkspaceExtensionSetting";

/** AppSettings bin-override field per engine (dsh's picker stays in
 *  DshConnectionCard, next to the host settings it interacts with). */
const BIN_FIELDS = {
  claude: "claudeBin",
  kimi: "kimiBin",
  grok: "grokBin",
  codex: "codexBin",
  pi: "piBin",
  omp: "ompBin",
  agy: "agyBin",
  opencode: "opencodeBin",
  qoder: "qoderBin",
  "qoder-cn": "qoderCnBin",
  minimax: "minimaxBin",
  codebuddy: "codebuddyBin",
} as const;
type BinEngine = keyof typeof BIN_FIELDS;

type SettingsChange = Partial<AppSettings> | ((latest: AppSettings) => Partial<AppSettings>);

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
    try {
      const next = await queueSettingsEdit(async () => {
        const latest = await ipc.getAppSettings();
        const patch = typeof change === "function" ? change(latest) : change;
        const updated = { ...latest, ...patch };
        await ipc.updateAppSettings(updated);
        return updated;
      });
      setSettings(next);
      setLoadError("");
      return null;
    } catch (e) {
      return String(e);
    }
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
  const editButton = (
    <Button
      variant="secondary"
      size="small"
      disabled={busy}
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

// ── 自定义 CLI 路径 ─────────────────────────────────────────────────────────

function BinPathRow({ engine }: { engine: BinEngine }) {
  const { t } = useTranslation();
  const { settings, save, loadError } = useEngineAppSettings();
  const [open, setOpen] = useState(false);
  const field = BIN_FIELDS[engine];
  const current = settings?.[field] ?? null;
  const status = useCachedCliStatus(engine);
  const path = status?.executablePath ?? current;
  const description = status?.bundled && path
    ? t("settings.cliDesktopPath", { path })
    : path ?? t("settings.cliCustomPathUnset");
  return (
    <>
      <RowShell
        anchor="cliBinPath"
        title={
          <>
            <span className="truncate">
              {t("settings.cliCustomPath", { name: CLI_DISPLAY_NAMES[engine] })}
            </span>
            <InfoTip label={t("settings.cliCustomPathDesc")} />
          </>
        }
        desc={description}
        loadError={loadError}
        onClick={settings ? () => setOpen(true) : undefined}
      >
        <RowChevron label={t("settings.cliCustomPath", { name: CLI_DISPLAY_NAMES[engine] })} />
      </RowShell>
      {open && (
        <BinPathDialog
          engine={engine}
          current={current}
          save={save}
          onClose={() => setOpen(false)}
        />
      )}
    </>
  );
}

function BinPathDialog({
  engine,
  current,
  save,
  onClose,
}: {
  engine: BinEngine;
  current: string | null;
  save: (patch: Partial<AppSettings>) => Promise<string | null>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(current ?? "");
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const field = BIN_FIELDS[engine];

  const commit = async (value: string | null) => {
    setSaving(true);
    try {
      const failed = await save({ [field]: value });
      if (failed) setError(failed);
      else {
        if (engine === "codex") {
          notifyCliConfigChanged();
          void refreshCodexPath();
        }
        onClose();
      }
    } finally {
      setSaving(false);
    }
  };

  return (
    <ModalShell
      onClose={onClose}
      label={t("settings.cliCustomPath", { name: CLI_DISPLAY_NAMES[engine] })}
      className="w-[480px] max-w-[calc(100vw-32px)] p-6"
    >
      <p className="text-title-3-medium text-text-primary">
        {t("settings.cliCustomPath", { name: CLI_DISPLAY_NAMES[engine] })}
      </p>
      <p className="mt-1.5 text-body-2-regular text-text-secondary">
        {t("settings.cliCustomPathDesc")}
      </p>
      <div className="mt-5 flex items-end gap-2">
        <div className="min-w-0 flex-1">
          <Input
            size="small"
            aria-label={t("settings.cliCustomPath", { name: CLI_DISPLAY_NAMES[engine] })}
            placeholder={t("settings.cliCustomPathUnset")}
            value={draft}
            onChange={setDraft}
          />
        </div>
        <Button
          variant="secondary"
          size="small"
          onClick={() =>
            void pickFile(t("settings.cliCustomPath", { name: CLI_DISPLAY_NAMES[engine] }), [])
              .then((path) => {
                if (path) setDraft(path);
              })
          }
        >
          {t("settings.cliCustomPathChoose")}
        </Button>
      </div>
      {error && <p className="mt-2 text-body-2-regular text-text-error-primary">{error}</p>}
      <div className="mt-5 flex justify-end gap-2">
        {current && (
          <Button variant="secondary" size="small" disabled={saving} onClick={() => void commit(null)}>
            {t("settings.cliCustomPathClear")}
          </Button>
        )}
        <Button variant="secondary" size="small" onClick={onClose}>
          {t("common.cancel")}
        </Button>
        <Button
          size="small"
          disabled={saving || !draft.trim() || draft.trim() === (current ?? "")}
          onClick={() => void commit(draft.trim())}
        >
          {t("common.confirm")}
        </Button>
      </div>
    </ModalShell>
  );
}

// ── 自定义 Codex 配置目录 ───────────────────────────────────────────────────

function CodexHomeRow() {
  const { t } = useTranslation();
  const { settings, save, loadError } = useEngineAppSettings();
  const [open, setOpen] = useState(false);
  const current = settings?.codexHome ?? null;
  return (
    <>
      <RowShell
        anchor="cliHomePath"
        title={
          <>
            <span className="truncate">{t("settings.cliCustomHome", { name: CLI_DISPLAY_NAMES.codex })}</span>
            <InfoTip label={t("settings.cliCustomHomeDesc")} />
          </>
        }
        desc={current ?? t("settings.cliCustomHomeUnset")}
        loadError={loadError}
        onClick={settings ? () => setOpen(true) : undefined}
      >
        <RowChevron label={t("settings.cliCustomHome", { name: CLI_DISPLAY_NAMES.codex })} />
      </RowShell>
      {open && (
        <CodexHomeDialog current={current} save={save} onClose={() => setOpen(false)} />
      )}
    </>
  );
}

function CodexHomeDialog({
  current,
  save,
  onClose,
}: {
  current: string | null;
  save: (patch: Partial<AppSettings>) => Promise<string | null>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(current ?? "");
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);

  const commit = async (value: string | null) => {
    setSaving(true);
    try {
      const failed = await save({ codexHome: value });
      if (failed) setError(failed);
      else {
        notifyCliConfigChanged();
        if (!isWeb) void refreshCodexPath();
        // 后端 update_app_settings 在 codexHome 变化时已 spawn_scan，无需重复触发。
        onClose();
      }
    } finally {
      setSaving(false);
    }
  };

  return (
    <ModalShell
      onClose={onClose}
      label={t("settings.cliCustomHome", { name: CLI_DISPLAY_NAMES.codex })}
      className="w-[480px] max-w-[calc(100vw-32px)] p-6"
    >
      <p className="text-title-3-medium text-text-primary">
        {t("settings.cliCustomHome", { name: CLI_DISPLAY_NAMES.codex })}
      </p>
      <p className="mt-1.5 text-body-2-regular text-text-secondary">
        {t("settings.cliCustomHomeDesc")}
      </p>
      <div className="mt-5 flex items-end gap-2">
        <div className="min-w-0 flex-1">
          <Input
            size="small"
            aria-label={t("settings.cliCustomHome", { name: CLI_DISPLAY_NAMES.codex })}
            placeholder={t("settings.cliCustomHomeUnset")}
            value={draft}
            onChange={setDraft}
          />
        </div>
        <Button
          variant="secondary"
          size="small"
          onClick={() =>
            void pickDirectory(t("settings.cliCustomHome", { name: CLI_DISPLAY_NAMES.codex })).then(
              (path) => {
                if (path) setDraft(path);
              },
            )
          }
        >
          {t("settings.cliCustomHomeChoose")}
        </Button>
      </div>
      {error && <p className="mt-2 text-body-2-regular text-text-error-primary">{error}</p>}
      <div className="mt-5 flex justify-end gap-2">
        {current && (
          <Button variant="secondary" size="small" disabled={saving} onClick={() => void commit(null)}>
            {t("settings.cliCustomPathClear")}
          </Button>
        )}
        <Button variant="secondary" size="small" onClick={onClose}>
          {t("common.cancel")}
        </Button>
        <Button
          size="small"
          disabled={saving || !draft.trim() || draft.trim() === (current ?? "")}
          onClick={() => void commit(draft.trim())}
        >
          {t("common.confirm")}
        </Button>
      </div>
    </ModalShell>
  );
}

// ── 自定义模型 ──────────────────────────────────────────────────────────────

function CustomModelsRow({ engine }: { engine: EngineId }) {
  const { t } = useTranslation();
  const { settings, save, loadError } = useEngineAppSettings();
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

interface CustomModelsProps {
  engine: EngineId;
  models: string[];
  save: (patch: SettingsChange) => Promise<string | null>;
  onClose: () => void;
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

function CustomModelsDialog({ engine, models, save, onClose }: CustomModelsProps) {
  const { t } = useTranslation();
  const editor = useCustomModelDraft(models);
  const { draft, error, setError } = editor;
  const [saving, setSaving] = useState(false);
  const writing = useRef(false);

  const commit = async () => {
    if (writing.current) return;
    writing.current = true;
    setSaving(true);
    try {
      const failed = await save((latest) => ({
        customModels: { ...latest.customModels, [engine]: draft },
      }));
      if (failed) {
        setError(failed);
        return;
      }
      // The chat model picker merges customModels on this event.
      notifyCliConfigChanged();
      onClose();
    } finally {
      writing.current = false;
      setSaving(false);
    }
  };

  return (
    <ModalShell onClose={onClose} label={t("settings.cliCustomModels")} className="w-[480px] max-w-[calc(100vw-32px)] p-6">
      <p className="text-title-3-medium text-text-primary">
        {t("settings.cliCustomModels")} · {CLI_DISPLAY_NAMES[engine]}
      </p>
      <p className="mt-1.5 text-body-2-regular text-text-secondary">
        {t("settings.cliCustomModelsDialogDesc")}
      </p>
      <CustomModelList editor={editor} />
      {error && <p className="mt-2 text-body-2-regular text-text-error-primary">{error}</p>}
      <div className="mt-5 flex justify-end gap-2">
        <Button variant="secondary" size="small" onClick={onClose}>
          {t("common.cancel")}
        </Button>
        <Button size="small" disabled={saving} onClick={() => void commit()}>
          {t("common.confirm")}
        </Button>
      </div>
    </ModalShell>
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
  return (
    <SettingsCard>
      {engine !== "dsh" && <OfficialRow cli={cli} onEdit={onEditOfficial} />}
      {engine !== "dsh" && (engine !== "codex" || !isWeb) && <BinPathRow engine={engine as BinEngine} />}
      {engine === "codex" && <CodexHomeRow />}
      <CustomModelsRow engine={engine} />
      {engine === "omp" && !isWeb && (
        <OmpWorkspaceExtensionsRow disabled={!cli.enabled || cli.busy} />
      )}
    </SettingsCard>
  );
}

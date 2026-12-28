/**
 * MCP 服务的新增 / 编辑表单：一次只填一种传输（stdio 用命令，远程用地址），
 * env / headers 用键值对列表。编辑态确认文件路径后读取原始值，提交时走
 * 版本比对的 update；新增走 create。
 *
 * 启停不在这张表单里：它是独立的 `mcp_set_enabled` 通道，表单不碰
 * （编辑态后端也会忽略 `enabled`，避免「改个参数」把停用状态重置）。
 */
import { useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import Loader2 from "lucide-react/dist/esm/icons/loader-2";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import Trash2 from "lucide-react/dist/esm/icons/trash-2";
import { Button } from "@/components/base/buttons/button";
import { Checkbox } from "@/components/base/checkbox/checkbox";
import { Input } from "@/components/base/input/input";
import { Select, SelectItem } from "@/components/base/select/select";
import { ModalShell } from "@/components/dialogs";
import { mcpApi } from "./api";
import { configErrorText } from "./labels";
import { ROW_ICON_BUTTON } from "./probe-ui";
import type {
  McpConfigEntry,
  McpConfigSource,
  McpCrudForm,
  McpServerInput,
  McpServerKeyValue,
} from "./types";

export type McpConfigFormMode = (
  { kind: "create"; source: McpConfigSource; path: string } | { kind: "edit"; entry: McpConfigEntry }
) & { options: McpCrudForm; workspace: string | null };

const EMPTY_INPUT: McpServerInput = {
  name: "",
  transport: "stdio",
  command: "",
  args: [],
  cwd: "",
  env: [],
  url: "",
  headers: [],
  enabled: true,
};

/** 参数 / env / headers 的多行编辑：一行一条，参数保留空格原样，键值对按
 *  第一个 `=` 拆分（值里可以再有 `=`）。 */
function kvToText(kvs: McpServerKeyValue[]): string {
  return kvs.map((item) => `${item.key}=${item.value}`).join("\n");
}

function textToKv(text: string): McpServerKeyValue[] {
  return text
    .split("\n")
    .filter((line) => line.trim().length > 0)
    .map((line) => {
      const eq = line.indexOf("=");
      if (eq < 0) return { key: line.trim(), value: "" };
      return { key: line.slice(0, eq).trim(), value: line.slice(eq + 1) };
    })
    .filter((item) => item.key.length > 0);
}

function argsToText(args: string[]): string {
  return args.join("\n");
}

/** 末尾的空行多半是多按了一次回车，不当作空参数；中间的空行保留。 */
function textToArgs(text: string): string[] {
  const trimmed = text.replace(/\n+$/, "");
  return trimmed ? trimmed.split("\n") : [];
}

function kvNeedsRawEditor(items: McpServerKeyValue[]): boolean {
  return items.some(({ key, value }) => /[=\r\n]/.test(key) || key !== key.trim() || /[\r\n]/.test(value));
}

function isConfigConflict(error: unknown): boolean {
  return (error as { code?: unknown } | null | undefined)?.code === "conflict";
}

function isHttpUrl(value: string): boolean {
  try {
    return ["http:", "https:"].includes(new URL(value).protocol);
  } catch {
    return false;
  }
}

function useConfigDraft(mode: McpConfigFormMode) {
  const { t } = useTranslation();
  const isEdit = mode.kind === "edit";
  const [form, setForm] = useState<McpServerInput>(EMPTY_INPUT);
  const [argsText, setArgsText] = useState("");
  const [envText, setEnvText] = useState("");
  const [headersText, setHeadersText] = useState("");
  const [loading, setLoading] = useState(isEdit);
  const [consentPath, setConsentPath] = useState<string | null>(null);
  const [confirmedPath, setConfirmedPath] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [conflict, setConflict] = useState(false);

  // 确认路径后回显原始值；读取失败时不渲染表单。
  useEffect(() => {
    if (mode.kind !== "edit") return;
    let cancelled = false;
    setLoading(true);
    setConsentPath(null);
    mcpApi
      .getRawEntry(mode.entry, mode.workspace, confirmedPath)
      .then((raw) => {
        if (cancelled) return;
        setForm(raw);
        setArgsText(argsToText(raw.args));
        setEnvText(kvToText(raw.env));
        setHeadersText(kvToText(raw.headers));
        setLoading(false);
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        const failure = error as { code?: unknown; message?: unknown } | null;
        if (failure?.code === "consent_required" && typeof failure.message === "string") {
          setConsentPath(failure.message);
          setLoading(false);
          return;
        }
        setConflict(isConfigConflict(error));
        setLoadError(configErrorText(t, error));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [mode, t, confirmedPath]);

  const patch = (part: Partial<McpServerInput>) =>
    setForm((value) => ({ ...value, ...part }));

  const isRemote = form.transport !== "stdio";
  const argsReadOnly = form.args.some((arg) => /[\r\n]/.test(arg));
  const envReadOnly = kvNeedsRawEditor(form.env);
  const headersReadOnly = kvNeedsRawEditor(form.headers);

  return {
    form, patch, conflict, setConflict, loading, consentPath, setConfirmedPath, loadError,
    isEdit, isRemote, argsReadOnly, envReadOnly, headersReadOnly,
    argsText, setArgsText, envText, setEnvText, headersText, setHeadersText,
  };
}

type ConfigDraft = ReturnType<typeof useConfigDraft>;

function validateDraft({ form, isEdit, isRemote }: ConfigDraft) {
  if (!form.name.trim()) return "mcp.form.errorName";
  if (!isEdit && !/^[a-zA-Z0-9_-]+$/.test(form.name.trim())) return "mcp.form.nameHint";
  if (isRemote && !isHttpUrl(form.url)) return "mcp.form.errorUrl";
  if (!isRemote && !form.command.trim()) return "mcp.form.errorCommand";
  return null;
}

function serverInput(draft: ConfigDraft): McpServerInput {
  const { form, isEdit, isRemote, argsReadOnly, envReadOnly, headersReadOnly } = draft;
  const { argsText, envText, headersText } = draft;
  const args = argsReadOnly || argsText === argsToText(form.args) ? form.args : textToArgs(argsText);
  const env = envReadOnly || envText === kvToText(form.env) ? form.env : textToKv(envText);
  const headers = headersReadOnly || headersText === kvToText(form.headers) ? form.headers : textToKv(headersText);
  return {
    ...form,
    name: isEdit ? form.name : form.name.trim(),
    args: isRemote ? [] : args,
    command: isRemote ? "" : form.command,
    cwd: isRemote ? "" : form.cwd,
    env: isRemote ? [] : env,
    url: isRemote ? form.url : "",
    headers: isRemote ? headers : [],
  };
}

interface FieldProps {
  draft: ConfigDraft;
  mode: McpConfigFormMode;
}

function CommandFields({ draft, mode }: FieldProps) {
  const { t } = useTranslation();
  const fieldId = useId();
  const { form, patch, argsReadOnly, argsText, setArgsText, envReadOnly, envText, setEnvText } = draft;
  return (
    <>
      <Input
        label={t("mcp.form.command")}
        placeholder="npx / uvx / node …"
        value={form.command}
        onChange={(value) => patch({ command: value })}
      />
      <div className="flex flex-col gap-1">
        <label htmlFor={`${fieldId}-args`} className="text-body-2-medium text-text-secondary">
          {t("mcp.form.args")}
        </label>
        <textarea
          id={`${fieldId}-args`}
          readOnly={argsReadOnly}
          value={argsText}
          onChange={(event) => setArgsText(event.target.value)}
          placeholder={t("mcp.form.argsPlaceholder")}
          rows={2}
          className="w-full rounded-lg border border-border-primary bg-background-primary-default px-3 py-2 font-mono text-body-2-regular text-text-primary outline-none focus:border-border-brand"
        />
        {argsReadOnly ? <RawEditorHint /> : null}
      </div>
      {mode.options.workingDirectory ? (
        <Input
          label={t("mcp.form.cwd")}
          hint={t("mcp.form.cwdHint")}
          value={form.cwd}
          onChange={(value) => patch({ cwd: value })}
        />
      ) : null}
      <div className="flex flex-col gap-1">
        <label htmlFor={`${fieldId}-env`} className="text-body-2-medium text-text-secondary">
          {t("mcp.form.env")}
        </label>
        <textarea
          id={`${fieldId}-env`}
          readOnly={envReadOnly}
          value={envText}
          onChange={(event) => setEnvText(event.target.value)}
          placeholder={t("mcp.form.envPlaceholder")}
          rows={3}
          className="w-full rounded-lg border border-border-primary bg-background-primary-default px-3 py-2 font-mono text-body-2-regular text-text-primary outline-none focus:border-border-brand"
        />
        {envReadOnly ? <RawEditorHint /> : null}
      </div>
    </>
  );
}

function RemoteFields({ draft }: Pick<FieldProps, "draft">) {
  const { t } = useTranslation();
  const fieldId = useId();
  const { form, patch, headersReadOnly, headersText, setHeadersText } = draft;
  return (
    <>
      <Input
        label={t("mcp.form.url")}
        placeholder="https://…"
        value={form.url}
        onChange={(value) => patch({ url: value })}
      />
      <div className="flex flex-col gap-1">
        <label htmlFor={`${fieldId}-headers`} className="text-body-2-medium text-text-secondary">
          {t("mcp.form.headers")}
        </label>
        <textarea
          id={`${fieldId}-headers`}
          readOnly={headersReadOnly}
          value={headersText}
          onChange={(event) => setHeadersText(event.target.value)}
          placeholder={t("mcp.form.headersPlaceholder")}
          rows={3}
          className="w-full rounded-lg border border-border-primary bg-background-primary-default px-3 py-2 font-mono text-body-2-regular text-text-primary outline-none focus:border-border-brand"
        />
        {headersReadOnly ? <RawEditorHint /> : null}
      </div>
    </>
  );
}

function ConfigFields({ draft, mode, error }: FieldProps & { error: string | null }) {
  const { t } = useTranslation();
  const { form, patch, isEdit, isRemote, conflict } = draft;
  const fieldId = useId();
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto pr-1">
      <Input
        label={t("mcp.form.name")}
        value={form.name}
        isDisabled={isEdit}
        hint={isEdit ? t("mcp.form.nameLocked") : t("mcp.form.nameHint")}
        onChange={(value) => patch({ name: value })}
      />
      <div className="flex flex-col gap-1">
        <span id={`${fieldId}-transport`} className="text-body-2-medium text-text-secondary">
          {t("mcp.form.transportLabel")}
        </span>
        <Select
          aria-labelledby={`${fieldId}-transport`}
          selectedKey={form.transport}
          onSelectionChange={(key) => {
            if (key != null) patch({ transport: String(key) as McpServerInput["transport"] });
          }}
        >
          {mode.options.transports.map((kind) => (
            <SelectItem key={kind} id={kind}>
              {t(`mcp.form.transport.${kind}`)}
            </SelectItem>
          ))}
        </Select>
      </div>
      {isRemote ? <RemoteFields draft={draft} /> : <CommandFields draft={draft} mode={mode} />}
      {!isEdit && mode.options.enabledOnCreate ? (
        <Checkbox isSelected={form.enabled} onChange={(enabled) => patch({ enabled })}>
          {t("mcp.form.enabledOnCreate")}
        </Checkbox>
      ) : null}
      {!isEdit && !mode.options.enabledOnCreate ? (
        <p className="text-caption-1-regular text-text-secondary">{t("mcp.form.nativeEnablement")}</p>
      ) : null}
      {error ? (
        <p role="status" className="text-body-2-regular text-text-error-primary">
          {conflict ? t("mcp.form.configChanged") : error}
        </p>
      ) : null}
    </div>
  );
}

function useConfigSubmission(
  draft: ConfigDraft,
  onSubmit: (input: McpServerInput) => Promise<void>,
  onClose: (refresh?: boolean) => void,
) {
  const { t } = useTranslation();
  const { isEdit, loading, consentPath, loadError, conflict, setConflict } = draft;
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const errorKey = validateDraft(draft);
  const validationError = errorKey ? t(errorKey) : null;
  const close = () => onClose(conflict);

  const submit = async () => {
    if (validationError || loading || consentPath || loadError || conflict || submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await onSubmit(serverInput(draft));
      onClose();
    } catch (error: unknown) {
      setConflict(isEdit && isConfigConflict(error));
      setSubmitError(configErrorText(t, error));
    } finally {
      setSubmitting(false);
    }
  };
  return { submitting, submitError, validationError, submit, close };
}

export function McpConfigFormDialog({
  mode,
  onSubmit,
  onClose,
}: {
  mode: McpConfigFormMode;
  onSubmit: (input: McpServerInput) => Promise<void>;
  onClose: (refresh?: boolean) => void;
}) {
  const { t } = useTranslation();
  const draft = useConfigDraft(mode);
  const { loading, loadError, consentPath, setConfirmedPath, isEdit, conflict } = draft;
  const { submitting, submitError, validationError, submit, close } = useConfigSubmission(draft, onSubmit, onClose);

  const title = mode.kind === "edit"
    ? t("mcp.form.titleEdit", { name: mode.entry.name })
    : t("mcp.form.titleCreate");
  const source = mode.kind === "edit" ? mode.entry.source : mode.source;
  const path = mode.kind === "edit" ? mode.entry.path : mode.path;

  return (
    <ModalShell
      onClose={close}
      label={title}
      className="w-[480px]"
      dialogClassName="flex max-h-[80vh] flex-col"
    >
      <h2 className="mb-3 text-heading-3 text-text-primary">{title}</h2>
      <p className="mb-3 break-all text-caption-1-regular text-text-secondary">
        {t(`mcp.source.${source}`)}: <span className="font-mono">{path}</span>
      </p>
      {loading ? (
        <div className="flex items-center gap-2 py-6 text-text-secondary">
          <Loader2 className="size-4 animate-spin" />
          <span className="text-body-2-regular">{t("mcp.form.loading")}</span>
        </div>
      ) : consentPath ? (
        <div className="flex flex-col gap-2 text-body-2-regular text-text-secondary">
          <p>{t("mcp.form.confirmRead")}</p>
          <p className="break-all font-mono">{consentPath}</p>
        </div>
      ) : loadError ? (
        <p role="alert" className="text-body-2-regular text-text-error-primary">
          {conflict ? t("mcp.form.configChanged") : loadError}
        </p>
      ) : (
        <ConfigFields draft={draft} mode={mode} error={submitError ?? validationError} />
      )}
      <div className="mt-4 flex items-center justify-between gap-2">
        <span className="text-caption-1-regular text-text-tertiary">
          {isEdit ? t("mcp.form.editNote") : ""}
        </span>
        <div className="flex gap-2">
          <Button variant="secondary" size="small" onClick={close}>
            {t("common.cancel")}
          </Button>
          {consentPath ? (
            <Button variant="primary" size="small" onClick={() => setConfirmedPath(consentPath)}>
              {t("mcp.form.readConfig")}
            </Button>
          ) : (
            <Button
              variant="primary"
              size="small"
              disabled={Boolean(validationError || loadError) || submitting || loading || conflict}
              onClick={() => void submit()}
            >
              {submitting
                ? t("mcp.form.saving")
                : isEdit
                  ? t("mcp.form.save")
                  : t("mcp.form.create")}
            </Button>
          )}
        </div>
      </div>
    </ModalShell>
  );
}

function RawEditorHint() {
  const { t } = useTranslation();
  return <p className="text-caption-1-regular text-text-secondary">{t("mcp.form.rawEditorHint")}</p>;
}

/** 删除确认：列出将要移除的来源与路径，强调会立即改配置文件。 */
export function McpDeleteConfirmDialog({
  entry,
  onConfirm,
  onClose,
}: {
  entry: McpConfigEntry;
  onConfirm: () => Promise<void>;
  onClose: (refresh?: boolean) => void;
}) {
  const { t } = useTranslation();
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [conflict, setConflict] = useState(false);
  const close = () => onClose(conflict);
  const confirm = async () => {
    if (deleting || conflict) return;
    setDeleting(true);
    setDeleteError(null);
    try {
      await onConfirm();
      onClose();
    } catch (error: unknown) {
      setConflict(isConfigConflict(error));
      setDeleteError(configErrorText(t, error));
    } finally {
      setDeleting(false);
    }
  };
  return (
    <ModalShell onClose={close} label={t("mcp.delete.title", { name: entry.name })}>
      <h2 className="text-heading-3 text-text-primary">
        {t("mcp.delete.title", { name: entry.name })}
      </h2>
      <p className="mt-2 text-body-2-regular text-text-secondary">
        {t("mcp.delete.message", { name: entry.name })}
      </p>
      <div className="mt-3 flex flex-col gap-1 rounded-lg bg-background-secondary-default p-3 text-caption-1-regular text-text-secondary">
        <span>
          {t("mcp.detail.source")}: {t(`mcp.source.${entry.source}`)}
        </span>
        <span className="break-all font-mono">{entry.path}</span>
      </div>
      {deleteError ? (
        <p role="alert" className="mt-3 text-body-2-regular text-text-error-primary">
          {conflict ? t("mcp.form.configChanged") : deleteError}
        </p>
      ) : null}
      <div className="mt-4 flex justify-end gap-2">
        <Button variant="secondary" size="small" onClick={close}>
          {t("common.cancel")}
        </Button>
        <Button
          variant="danger"
          size="small"
          disabled={deleting || conflict}
          onClick={() => void confirm()}
        >
          {deleting ? t("mcp.form.saving") : t("mcp.delete.confirm")}
        </Button>
      </div>
    </ModalShell>
  );
}

export function EntryActionButtons({
  entry,
  onEdit,
  onDelete,
}: {
  entry: McpConfigEntry;
  onEdit?: () => void;
  onDelete?: () => void;
}) {
  const { t } = useTranslation();
  return (
    <>
      {entry.updatable === true && onEdit ? (
        <button
          type="button"
          aria-label={t("mcp.row.edit", { name: entry.name })}
          title={t("mcp.row.edit", { name: entry.name })}
          onClick={(event) => {
            event.stopPropagation();
            onEdit();
          }}
          className={ROW_ICON_BUTTON}
        >
          <Pencil className="size-3.5" />
        </button>
      ) : null}
      {entry.deletable === true && onDelete ? (
        <button
          type="button"
          aria-label={t("mcp.row.delete", { name: entry.name })}
          title={t("mcp.row.delete", { name: entry.name })}
          onClick={(event) => {
            event.stopPropagation();
            onDelete();
          }}
          className={ROW_ICON_BUTTON}
        >
          <Trash2 className="size-3.5" />
        </button>
      ) : null}
    </>
  );
}

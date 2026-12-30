/**
 * 编辑官方配置 dialog: one raw-text pane per native config file of the
 * engine's 官方配置 (claude settings.json; codex config.toml + auth.json;
 * kimi/grok config.toml). Panes come from `official_config_read`, so the
 * frontend never hardcodes paths or formats.
 *
 * The backend retires known legacy channel writes before reading these
 * files; migration conflicts are shown without overwriting either copy.
 */
import { useEffect, useState } from "react";
import X from "lucide-react/dist/esm/icons/x";
import { Button } from "@/components/base/buttons/button";
import { TextArea } from "@/components/base/input/textarea";
import { ConfirmDialog, ModalShell } from "@/components/dialogs";
import { ipc, type OfficialConfigFile } from "@/lib/ipc";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import type { CliConfigState } from "./useCliConfig";
import { isWeb } from "@/lib/platform";
import { errorText } from "@/lib/errors";

/** Client-side JSON check so the save button disables before the round-trip;
 *  TOML panes rely on the backend's parse error, shown inline. */
function jsonErrorOf(format: string, content: string): string | null {
  if (format !== "json") return null;
  try {
    const value: unknown = JSON.parse(content);
    if (!value || typeof value !== "object" || Array.isArray(value)) return "object";
    return null;
  } catch {
    return "syntax";
  }
}

export function CliOfficialEditDialog({ cli }: { cli: CliConfigState }) {
  if (isWeb || !cli.enabled || !cli.officialEditing) return null;
  // Mount a fresh set of panes synchronously for each engine and reopen.
  return <OfficialEditor key={cli.engine} cli={cli} />;
}

function initialDraft(file: OfficialConfigFile): string {
  return file.format === "json" && !file.exists && !file.content ? "{\n}\n" : file.content;
}

function useOfficialFiles(engine: CliConfigState["engine"]) {
  const [paths, setPaths] = useState<string[] | null>(null);
  const [files, setFiles] = useState<OfficialConfigFile[] | null>(null);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [loadError, setLoadError] = useState("");

  // Only resolve paths on open. Reading the files needs a separate user action.
  useEffect(() => {
    let cancelled = false;
    void ipc.providerFilePaths(engine).then(
      (result) => { if (!cancelled) setPaths(result); },
      (error) => { if (!cancelled) setLoadError(errorText(error)); },
    );
    return () => { cancelled = true; };
  }, [engine]);

  async function allowRead() {
    if (!paths) return;
    setPaths(null);
    try {
      const read = await ipc.officialConfigRead(engine, paths);
      setFiles(read);
      setDrafts(Object.fromEntries(read.map((file) => [file.path, initialDraft(file)])));
    } catch (error) {
      setLoadError(errorText(error));
    }
  }
  return { paths, allowRead, files, drafts, setDrafts, loadError };
}

function OfficialFilePane({
  file, draft, multiple, onChange, t,
}: {
  file: OfficialConfigFile;
  draft: string;
  multiple: boolean;
  onChange: (content: string) => void;
  t: CliConfigState["t"];
}) {
  const jsonError = jsonErrorOf(file.format, draft);
  const formatJson = () => {
    if (jsonError) return;
    onChange(JSON.stringify(JSON.parse(draft), null, 2) + "\n");
  };
  return (
    <div key={file.path} className="flex flex-col gap-2">
      <div className="flex items-center justify-between gap-2">
        <code className="min-w-0 flex-1 truncate font-mono text-body-2-regular text-text-secondary">
          {file.path}
        </code>
        {file.format === "json" && (
          <button
            type="button"
            onClick={formatJson}
            className="shrink-0 rounded-lg border border-border-button-default px-2 py-0.5 text-body-2-medium text-text-secondary transition-colors hover:bg-background-secondary-hover"
          >
            {t("settings.cliFormatJson")}
          </button>
        )}
      </div>
      <TextArea
        mono
        rows={file.format === "json" && multiple ? 6 : 12}
        spellCheck={false}
        aria-label={file.path}
        value={draft}
        onChange={onChange}
        isInvalid={jsonError != null}
        hint={
          jsonError === "object"
            ? t("settings.cliOfficialEditJsonObject")
            : jsonError
              ? t("settings.cliOfficialEditJsonInvalid")
              : undefined
        }
        inputClassName="whitespace-pre"
      />
    </div>
  );
}

function OfficialEditor({ cli }: { cli: CliConfigState }) {
  const { t, engine, setOfficialEditing, saveOfficialConfig, busy } = cli;
  const { paths, allowRead, files, drafts, setDrafts, loadError } = useOfficialFiles(engine);
  const [saveError, setSaveError] = useState("");
  const invalid = (files ?? []).some((f) => jsonErrorOf(f.format, drafts[f.path] ?? "") != null);

  const error = loadError || saveError;
  if (paths) {
    return (
      <ConfirmDialog
        message={t("settings.cliOfficialReadConsent", { name: CLI_DISPLAY_NAMES[engine] })}
        confirmLabel={t("settings.cliOfficialReadAllow")}
        initialFocus="none"
        onConfirm={() => void allowRead()}
        onCancel={() => setOfficialEditing(false)}
      >
        <ul className="mt-3 flex max-h-60 flex-col gap-2 overflow-y-auto break-all font-mono text-body-2-regular text-text-secondary">
          {paths.map((path) => <li key={path}>{path}</li>)}
        </ul>
      </ConfirmDialog>
    );
  }

  const save = async () => {
    if (!files) return;
    setSaveError("");
    // A CLI may have rotated its login while the user edited the adjacent
    // TOML pane. Do not write an unchanged file from the original snapshot.
    const changes = files
      .filter(file => drafts[file.path] !== initialDraft(file))
      .map(({ path, version }) => ({ path, content: drafts[path], version }));
    if (changes.length === 0) return setOfficialEditing(false);
    const error = await saveOfficialConfig(changes, files.map((file) => file.path));
    if (error) setSaveError(error);
  };

  return (
    <ModalShell
      label={t("settings.cliOfficialEditTitle", { name: CLI_DISPLAY_NAMES[engine] })}
      onClose={() => setOfficialEditing(false)}
      className="max-h-[calc(100vh-48px)] w-[640px] max-w-[calc(100vw-32px)] overflow-y-auto p-6"
    >
      <div className="flex items-start justify-between gap-4">
        <p className="text-title-3-medium text-text-primary">
          {t("settings.cliOfficialEditTitle", { name: CLI_DISPLAY_NAMES[engine] })}
        </p>
        <button
          type="button"
          aria-label={t("common.cancel")}
          onClick={() => setOfficialEditing(false)}
          className="flex size-7 shrink-0 items-center justify-center rounded-lg text-foreground-icon-secondary hover:bg-background-secondary-hover hover:text-foreground-icon-primary"
        >
          <X className="size-4" aria-hidden />
        </button>
      </div>
      <p className="mt-1.5 text-body-2-regular text-text-secondary">
        {t("settings.cliOfficialEditDesc")}
      </p>

      <div className="mt-5 flex flex-col gap-5">
        {!files && !loadError && (
          <p className="text-body-2-regular text-text-tertiary">{t("common.loading")}</p>
        )}
        {files?.map((file) => (
          <OfficialFilePane
            key={file.path}
            file={file}
            draft={drafts[file.path] ?? ""}
            multiple={files.length > 1}
            onChange={(content) => setDrafts((d) => ({ ...d, [file.path]: content }))}
            t={t}
          />
        ))}
        {error && (
          <p role="alert" className="text-body-2-regular text-text-error-primary">
            {error === "CCGUI_OFFICIAL_CONFIG_CHANGED" ? t("settings.cliOfficialChanged") : error}
          </p>
        )}
      </div>

      <div className="mt-5 flex justify-end gap-2">
        <Button variant="secondary" size="small" onClick={() => setOfficialEditing(false)}>
          {t("common.cancel")}
        </Button>
        <Button
          size="small"
          disabled={busy || !files || invalid || Boolean(loadError)}
          onClick={() => void save()}
        >
          {t("common.confirm")}
        </Button>
      </div>
    </ModalShell>
  );
}

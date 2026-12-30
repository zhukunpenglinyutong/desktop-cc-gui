import { ConfirmDialog } from "@/components/dialogs";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { ProviderDialog } from "./ProviderDialog";
import {
  claudeSettingsJson,
  codexAuthJson,
  codexConfigToml,
  providerModelConnection,
} from "./providers";
import type { CliConfigState } from "./useCliConfig";

/** Add/edit provider dialog; the stored settingsConfig becomes the initial
 *  editor text for claude (settings.json) and codex (config.toml/auth.json). */
export function CliProviderDialog({ cli }: { cli: CliConfigState }) {
  const { t, engine, dialog, setDialog, saveProvider } = cli;
  if (!dialog) return null;
  const entry = dialog.entry;
  return (
    <ProviderDialog
      key={`${engine}:${dialog.entry?.id ?? ""}`}
      engine={engine}
      title={
        dialog.entry
          ? t("settings.cliDialogEdit")
          : t("settings.cliDialogAddEngine", { name: CLI_DISPLAY_NAMES[engine] })
      }
      initial={
          entry
          ? {
              name: entry.name,
              remark: entry.remark,
              ...providerModelConnection(engine, entry),
              model: entry.model,
              models: entry.models,
              settingsJson: engine === "claude" ? claudeSettingsJson(entry.raw) : "",
              configToml: engine === "codex" ? codexConfigToml(entry.raw) : "",
              authJson: engine === "codex" ? codexAuthJson(entry.raw) : "",
            }
          : undefined
      }
      busy={cli.busy}
      error={cli.error}
      onSubmit={saveProvider}
      onCancel={() => setDialog(null)}
    />
  );
}

/** Channel deletion confirmation. */
export function CliDeleteConfirm({ cli }: { cli: CliConfigState }) {
  const { t, pendingDelete, setPendingDelete, confirmDelete } = cli;
  if (!pendingDelete) return null;
  return (
    <ConfirmDialog
      danger
      message={t("settings.cliDeleteConfirm", { name: pendingDelete.name })}
      onConfirm={confirmDelete}
      onCancel={() => setPendingDelete(null)}
    />
  );
}

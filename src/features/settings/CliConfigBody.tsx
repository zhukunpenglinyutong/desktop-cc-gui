import { useState } from "react";
import Plus from "lucide-react/dist/esm/icons/plus";
import { Button } from "@/components/base/buttons/button";
import {
  SettingsCard,
  SettingsSectionLabel,
} from "@/components/application/settings/settings-rows";
import { WorkspaceSortableList } from "@/components/application/ai-chat/workspace-sortable-list";
import { ipc } from "@/lib/ipc";
import { PSEUDO_LOCAL, type EngineId } from "./providers";
import { ChannelRow } from "./CliChannelRow";
import { CliEngineCard } from "./CliEngineCard";
import { CliEngineSettingsCard } from "./CliEngineSettingsCard";
import { CliImportMenu } from "./CliImportMenu";
import { CliSyncBanner } from "./CliSyncBanner";
import { DshHostSection } from "./DshHostSection";
import { PiFamilyAuthSection } from "./PiFamilyAuthSection";
import { CodeBuddyAuthSection } from "./CodeBuddyAuthSection";
import type { CliConfigState } from "./useCliConfig";

/** Engines cc-switch manages — the import dropdown only shows on these tabs. */
const CCS_IMPORT_ENGINES: readonly EngineId[] = ["claude", "codex", "grok"];

function ChannelToolbar({ cli }: { cli: CliConfigState }) {
  const { t, engine, busy, setDialog, syncCcSwitch, importCcSwitchFile } = cli;
  return (
    <div className="flex items-center justify-between gap-3">
      <SettingsSectionLabel anchor="cliChannels">
        {t("settings.cliChannels")}
        <span className="ml-2 text-body-2-regular font-normal text-text-tertiary">
          {t("settings.cliChannelsHint")}
        </span>
      </SettingsSectionLabel>
      <div className="flex shrink-0 items-center gap-2">
        {CCS_IMPORT_ENGINES.includes(engine) && (
          <CliImportMenu
            busy={busy}
            onSyncAuto={() => void syncCcSwitch(engine)}
            onImportFile={() => void importCcSwitchFile()}
          />
        )}
        <Button
          size="small"
          leadingIcon={Plus}
          disabled={busy}
          onClick={() => setDialog({})}
        >
          {t("settings.cliDialogAdd")}
        </Button>
      </div>
    </div>
  );
}

function ProviderChannels({ cli }: { cli: CliConfigState }) {
  const { t, engine, busy, entries, currentId, mutate, activate, setDialog, setPendingDelete } = cli;
  return (
    <div className="flex w-full flex-col gap-2">
      <ChannelToolbar cli={cli} />
      <SettingsCard>
        <WorkspaceSortableList
          items={entries}
          onReorder={(ids) => void mutate(() => ipc.reorderProviders(engine, ids))}
          renderItem={(entry, drag) => (
            <ChannelRow
              engine={engine}
              entry={entry}
              current={currentId === entry.id}
              busy={busy}
              drag={drag}
              onToggle={(on) => activate(on ? entry.id : PSEUDO_LOCAL)}
              onEdit={() => setDialog({ entry })}
              onDelete={() => setPendingDelete(entry)}
            />
          )}
        />
      </SettingsCard>

      {entries.length === 0 && (
        <div className="mt-3 rounded-2xl border border-dashed border-border-button-default px-4 py-6 text-center">
          <p className="text-body-medium text-text-primary">
            {t("settings.cliEmptyTitle")}
          </p>
          <p className="mt-1 text-body-2-regular text-text-secondary">
            {t("settings.cliEmptyDesc")}
          </p>
        </div>
      )}
    </div>
  );
}

/**
 * The loaded CLI config UI:
 *   cc-switch sync banner (when the store changed)
 *   → 引擎设置 card (enable switch)
 *   → everything below the switch lives in one overlay wrapper so a disabled
 *     engine masks all of it (auth sections are not mounted at all while
 *     disabled — they read credential stores):
 *       官方配置 fallback row
 *       → Pi-family auth section (pi/omp only)
 *       → DSH local host section (dsh only)
 *       → 供应商渠道 card (avatar/switch/⋯-menu rows + drag sorting)
 *       → empty state.
 */
export function CliConfigBody({ cli }: { cli: CliConfigState }) {
  const { t, engine, ccStatus, busy, enabled, mutate, syncCcSwitch, dismissCcSwitch } = cli;
  // pi/omp official files are never cc-gui-managed: their 编辑 entry opens
  // the models.json/models.yml editor already living in the auth section.
  const [customEditorSignal, setCustomEditorSignal] = useState(0);

  return (
    <>
      {ccStatus?.changed && (
        <CliSyncBanner
          providers={ccStatus.providers}
          busy={busy}
          onSync={() => void syncCcSwitch("all")}
          onDismiss={dismissCcSwitch}
        />
      )}

      <CliEngineCard
        engine={engine}
        enabled={enabled}
        busy={busy}
        onToggleEnabled={(on) => void mutate(() => ipc.setEngineEnabled(engine, on))}
      />

      <div className="relative flex w-full flex-col gap-6">
        <CliEngineSettingsCard
          cli={cli}
          onEditOfficial={() => {
            if (engine === "pi" || engine === "omp") setCustomEditorSignal((n) => n + 1);
            else cli.setOfficialEditing(true);
          }}
        />

        {/* Auth sections read the CLI's own credential store: a disabled
         *  engine must not mount them (the overlay below is visual only). */}
        {enabled && (engine === "pi" || engine === "omp") && (
          <PiFamilyAuthSection engine={engine} openCustomEditorSignal={customEditorSignal} />
        )}
        {enabled && engine === "codebuddy" && <CodeBuddyAuthSection />}
        {enabled && engine === "dsh" && <DshHostSection />}

        <ProviderChannels cli={cli} />

        {!enabled && (
          <div className="absolute inset-0 z-10 flex items-start justify-center rounded-2xl bg-background-primary-default/70 pt-10 backdrop-blur-[1px]">
            <p className="rounded-xl border border-border-button-default bg-background-primary-default px-4 py-2 text-body-2-medium text-text-secondary shadow-sm">
              {t("settings.cliDisabledOverlay")}
            </p>
          </div>
        )}
      </div>
    </>
  );
}

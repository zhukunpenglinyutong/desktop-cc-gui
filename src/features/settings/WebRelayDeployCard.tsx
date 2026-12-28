import { useState } from "react";
import { useTranslation } from "react-i18next";
import CircleAlert from "lucide-react/dist/esm/icons/circle-alert";
import { Button } from "@/components/base/buttons/button";
import { InfoTip } from "@/components/base/tooltip/tooltip";
import { Input } from "@/components/base/input/input";
import {
  SettingsCard,
  SettingsRow,
} from "@/components/application/settings/settings-rows";
import { ipc } from "@/lib/ipc";
import { pickSavePath } from "@/lib/platform";
import { reserveRelayResult, useRelayTask, type RelayTasks } from "./useRelayTask";
import { saveAccessSettings } from "./useWebAccessTask";

type DeployProps = {
  relayTasks: RelayTasks;
  /** Current pairing key, so the exported pack and the field never disagree. */
  relayKey: string;
  onRelayKeyChange: (key: string) => void;
  /** Adopt the URL + key a deploy produced into the relay card's fields. */
  onDeployed: (url: string, key: string) => void;
};

function useDeployment({ relayKey, relayTasks, onRelayKeyChange, onDeployed }: DeployProps) {
  const task = useRelayTask(relayTasks);
  const { t } = useTranslation();
  /** Cloudflare API Token for the one-click deploy; kept in memory only —
   *  deploying is a once-per-user action, so storing a credential that can
   *  edit the whole account buys nothing. */
  const [apiToken, setApiToken] = useState("");
  /** Cloudflare Account ID, for account-owned tokens (`cfat_…`): those may not
   *  list accounts, so the id has to come from the user. Left blank with a user
   *  token, the backend reads the account by itself. Not a credential, but it
   *  lives next to the token and is only useful while one is in the field. */
  const [accountId, setAccountId] = useState("");
  const [success, setSuccess] = useState<string | null>(null);

  const deployRelay = () => task.run(async () => {
    setSuccess(null);
    const acceptResult = reserveRelayResult();
    const result = await ipc.relayDeploy(apiToken.trim(), accountId.trim() || null);
    const isCurrent = acceptResult();
    if (!isCurrent()) return;
    if (task.mounted.current) {
      onDeployed(result.url, result.key);
      setApiToken("");
      setAccountId("");
    }

    // Cloudflare never shows this one-time key again. Finish the requested
    // save on navigation, unless a newer result has taken its place.
    await saveAccessSettings({
      webRelayUrl: result.url || null,
      webRelayKey: result.key || null,
    }, isCurrent);
    if (task.mounted.current && isCurrent()) {
      setSuccess(t("settings.webRelayDeployed", { account: result.accountName }));
    }
  });

  const exportDeployPack = () => task.run(async () => {
    const path = await pickSavePath(t("settings.webRelayExportSource"), "ccgui-relay.zip");
    if (!path || !task.mounted.current) return;
    setSuccess(null);
    const key = await ipc.relayDeployPack(path, relayKey.trim() || null);
    if (task.mounted.current && !relayKey.trim()) onRelayKeyChange(key);
  });

  const tone: "error" | "success" | "hint" = task.error ? "error" : success ? "success" : "hint";
  return {
    accountId, setAccountId, apiToken, setApiToken, exportDeployPack, deployRelay,
    deployBusy: task.busy,
    statusText: task.error ?? success ?? t("settings.webRelayDeployHint"),
    tone,
  };
}

/**
 * 部署中转: one-click deploy of the relay Worker into the user's own
 * Cloudflare account, or export of the wrangler project for a manual deploy.
 */
export function WebRelayDeployCard(props: DeployProps) {
  const { t } = useTranslation();
  const {
    accountId, setAccountId, apiToken, setApiToken, exportDeployPack, deployRelay,
    deployBusy, statusText, tone,
  } = useDeployment(props);

  return (
    <SettingsCard>
      <SettingsRow
        anchor="webRelayDeploy"
        label={t("settings.webRelayDeploy")}
        labelAdornment={<InfoTip label={statusText} icon={CircleAlert} tone={tone} />}
      >
        <div className="flex items-center gap-2">
          <Button size="small" variant="secondary" disabled={deployBusy} onClick={exportDeployPack}>
            {t("settings.webRelayExportSource")}
          </Button>
          <Button
            size="small"
            variant="primary"
            disabled={deployBusy || !apiToken.trim()}
            onClick={deployRelay}
          >
            {t("settings.webRelayDeployNow")}
          </Button>
        </div>
      </SettingsRow>
      <div className="flex w-full flex-col gap-2 pt-3 pr-3 pb-3">
        <Input
          aria-label={t("settings.webRelayAccountId")}
          size="small"
          placeholder={t("settings.webRelayAccountIdPlaceholder")}
          value={accountId}
          isReadOnly={deployBusy}
          onChange={setAccountId}
        />
        <Input
          aria-label={t("settings.webRelayApiKey")}
          type="password"
          size="small"
          placeholder={t("settings.webRelayApiKeyPlaceholder")}
          value={apiToken}
          isReadOnly={deployBusy}
          onChange={setApiToken}
        />
      </div>
    </SettingsCard>
  );
}

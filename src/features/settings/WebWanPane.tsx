import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { SettingsCard } from "@/components/application/settings/settings-rows";
import { errorText } from "@/lib/errors";
import { readEditorSettings } from "./settings-write";
import { saveAccessSettings, useAccessTask } from "./useWebAccessTask";
import { isWeb } from "@/lib/platform";
import { WebRelayDeployCard } from "./WebRelayDeployCard";
import { WebRelayCard } from "./WebRelayCard";
import { WebAuthCard } from "./WebAuthCard";
import { WebDevicesCard } from "./WebDevicesCard";

/**
 * 外网访问 pane: relay deploy, relay connection, pairing authorization, and
 * device approvals. All of it decides who can reach this desktop, so a
 * web-access client gets a desktop-only notice (the bridge refuses these
 * commands and keeps the desktop's values on settings writes).
 */
export function WebWanPane({ onInfoRefresh }: { onInfoRefresh: () => void }) {
  return isWeb ? <WanDesktopOnlyNotice /> : <WanControls onInfoRefresh={onInfoRefresh} />;
}

function WanDesktopOnlyNotice() {
  const { t } = useTranslation();
  return (
    <SettingsCard>
      <p className="px-4 py-3.5 text-body-regular text-text-secondary">
        {t("settings.webWanDesktopOnly")}
      </p>
    </SettingsCard>
  );
}

/** The relay URL/key fields are shared between the deploy card (which fills
 *  them) and the relay card (which edits them), so they live here. */
function WanControls({ onInfoRefresh }: { onInfoRefresh: () => void }) {
  const relayTasks = useAccessTask();
  const [loadError, setLoadError] = useState<string | null>(null);
  const edited = useRef({ url: false, key: false });
  const [relayUrl, setUrl] = useState("");
  const [relayKey, setKey] = useState("");

  useEffect(() => {
    let current = true;
    void readEditorSettings().then((settings) => {
      if (!current) return;
      if (!edited.current.url) setUrl(settings.webRelayUrl ?? "");
      if (!edited.current.key) setKey(settings.webRelayKey ?? "");
    }).catch((error) => {
      if (current) setLoadError(errorText(error));
    });
    return () => { current = false; };
  }, []);

  function setRelayUrl(url: string) {
    edited.current.url = true;
    setUrl(url);
  }

  function setRelayKey(key: string) {
    edited.current.key = true;
    setKey(key);
  }

  async function saveRelayFields(url: string, key: string, isCurrent = () => relayTasks.mounted.current) {
    await saveAccessSettings({ webRelayUrl: url || null, webRelayKey: key || null }, isCurrent);
  }

  return (
    <>
      {loadError && <p role="alert" className="text-body-2-regular text-text-error-primary">{loadError}</p>}
      <div className="flex w-full items-stretch gap-2">
        <div className="flex min-w-0 flex-1">
          <WebRelayDeployCard
            relayKey={relayKey}
            onRelayKeyChange={setRelayKey}
            onDeployed={(url, key) => {
              setRelayUrl(url);
              setRelayKey(key);
            }}
            relayTasks={relayTasks}
            saveRelayFields={saveRelayFields}
          />
        </div>
        <div className="flex min-w-0 flex-1">
          <WebRelayCard
            relayUrl={relayUrl}
            relayKey={relayKey}
            onRelayUrlChange={setRelayUrl}
            onRelayKeyChange={setRelayKey}
            relayTasks={relayTasks}
            onInfoRefresh={onInfoRefresh}
          />
        </div>
        <div className="flex min-w-0 flex-1">
          <WebAuthCard />
        </div>
      </div>
      <WebDevicesCard />
    </>
  );
}

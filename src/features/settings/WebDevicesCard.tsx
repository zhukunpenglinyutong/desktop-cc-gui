import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import Smartphone from "lucide-react/dist/esm/icons/smartphone";
import { Button } from "@/components/base/buttons/button";
import { Input } from "@/components/base/input/input";
import {
  SettingsCard,
  SettingsRow,
} from "@/components/application/settings/settings-rows";
import { ipc, type WebDevice } from "@/lib/ipc";
import { listenWebDevices } from "@/lib/events";
import { useTauriEvent } from "@/hooks/use-tauri-event";
import { useAccessSnapshot, useAccessTask } from "./useWebAccessTask";

const platforms = [
  [/iPhone/, "iPhone"],
  [/iPad/, "iPad"],
  [/Android/, "Android"],
  [/Macintosh/, "Mac"],
  [/Windows/, "Windows"],
  [/Linux/, "Linux"],
] as const;

// More specific tokens first: Edge and Opera also advertise Chrome.
const browsers = [
  [/Edg\//, "Edge"],
  [/OPR\//, "Opera"],
  [/Firefox\//, "Firefox"],
  [/Chrome\//, "Chrome"],
  [/Safari\//, "Safari"],
] as const;

/** "iPhone · Safari": the raw UA is unreadable in a list row. */
function summarizeUa(ua: string): string {
  const os = platforms.find(([pattern]) => pattern.test(ua))?.[1];
  const browser = browsers.find(([pattern]) => pattern.test(ua))?.[1];
  return [os, browser].filter(Boolean).join(" · ");
}

function DeviceName({ device }: { device: WebDevice }) {
  const { t } = useTranslation();
  const approved = device.approvedAt !== null;
  return (
    <div className="flex min-w-0 flex-1 flex-col">
      <span className="truncate text-body-regular text-text-primary">
        {device.name ||
          summarizeUa(device.userAgent) ||
          t("settings.webDeviceAnonymous")}
      </span>
      <span className="truncate text-body-2-regular text-text-secondary">
        {/* Matches the code the phone shows while it waits for approval. */}
        {device.id.slice(0, 8).toUpperCase()} ·{" "}
        {approved
          ? t("settings.webDeviceApproved")
          : t("settings.webDevicePending")}
      </span>
    </div>
  );
}

type RowProps = {
  device: WebDevice;
  refresh: () => Promise<void>;
};

function useDeviceActions({ device, refresh }: RowProps) {
  const [renaming, setRenaming] = useState(false);
  const [renameValue, setRenameValue] = useState("");
  const cancelled = useRef(false);
  const task = useAccessTask();

  function change(action: (id: string) => Promise<boolean>) {
    void task.run(async () => {
      await action(device.id);
      if (!task.mounted.current) return;
      setRenaming(false);
      await refresh();
    });
  }

  function saveRename() {
    if (!cancelled.current) change((id) => ipc.webDeviceRename(id, renameValue.trim()));
  }

  function beginRename() {
    setRenameValue(device.name ?? "");
    cancelled.current = false;
    setRenaming(true);
  }

  function cancelRename() {
    cancelled.current = true;
    setRenaming(false);
    task.setError(null);
  }

  return { task, renaming, renameValue, setRenameValue, beginRename, cancelRename, saveRename, change };
}

function DeviceRow({ device, refresh }: RowProps) {
  const { t } = useTranslation();
  const approved = device.approvedAt !== null;
  const {
    task, renaming, renameValue, setRenameValue, beginRename, cancelRename, saveRename, change,
  } = useDeviceActions({ device, refresh });

  return (
    <>
      <div className="flex w-full items-center gap-3 border-t border-separator-border py-2.5 pr-3">
        <Smartphone
          className="size-4 shrink-0 text-foreground-icon-tertiary"
          aria-hidden
        />
        {renaming ? (
          <Input
            autoFocus
            isReadOnly={task.busy}
            size="small"
            aria-label={t("settings.webDeviceRename")}
            placeholder={summarizeUa(device.userAgent)}
            value={renameValue}
            onChange={setRenameValue}
            className="min-w-0 flex-1"
            onKeyDown={(event) => {
              if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return;
              if (event.key === "Enter") saveRename();
              if (event.key === "Escape") cancelRename();
            }}
            onBlur={(event) => {
              // Revocation takes priority over a pending rename. Submitting
              // the rename here would disable the button before click.
              const target = event.relatedTarget;
              if (target instanceof HTMLElement && target.dataset.revokeDevice === device.id) return;
              saveRename();
            }}
          />
        ) : (
          <DeviceName device={device} />
        )}
        {approved ? (
          <>
            <button
              type="button"
              disabled={task.busy || renaming}
              aria-label={t("settings.webDeviceRename")}
              title={t("settings.webDeviceRename")}
              onClick={beginRename}
              className="flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg text-foreground-icon-secondary transition-colors hover:bg-background-secondary-hover hover:text-foreground-icon-primary"
            >
              <Pencil className="size-4" aria-hidden />
            </button>
            <Button
              data-revoke-device={device.id}
              size="small"
              variant="secondary"
              disabled={task.busy}
              onPointerDown={(event) => event.currentTarget.focus()}
              onClick={() => change(ipc.webDeviceRevoke)}
            >
              {t("settings.webDeviceRevoke")}
            </Button>
          </>
        ) : (
          <div className="flex shrink-0 items-center gap-2">
            <Button size="small" variant="secondary" disabled={task.busy} onClick={() => change(ipc.webDeviceRevoke)}>
              {t("settings.webDeviceCancel")}
            </Button>
            <Button size="small" variant="primary" disabled={task.busy} onClick={() => change(ipc.webDeviceApprove)}>
              {t("settings.webDeviceApprove")}
            </Button>
          </div>
        )}
      </div>
      {task.error && <p role="alert" className="py-2 text-body-2-regular text-text-error-primary">{task.error}</p>}
    </>
  );
}

/** 设备授权: a paired browser waits here until 授权 lets it in. */
export function WebDevicesCard() {
  const { t } = useTranslation();
  const { value: devices, error, refresh } = useAccessSnapshot<WebDevice[]>([], ipc.webDevices);
  useTauriEvent(() => listenWebDevices(refresh));

  return (
    <SettingsCard>
      <SettingsRow anchor="webDevices" label={t("settings.webDevices")} />
      {error && <p role="alert" className="py-2 text-body-2-regular text-text-error-primary">{error}</p>}
      {devices.length === 0 ? (
        <p className="pt-3 pr-3 pb-3 text-body-2-regular text-text-secondary">
          {t("settings.webDevicesEmpty")}
        </p>
      ) : (
        <div className="flex w-full flex-col">
          {devices.map((device) => (
            <DeviceRow key={device.id} device={device} refresh={refresh} />
          ))}
        </div>
      )}
    </SettingsCard>
  );
}

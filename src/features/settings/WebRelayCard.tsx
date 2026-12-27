import { useTranslation } from "react-i18next";
import { Focusable } from "react-aria-components";
import { Button } from "@/components/base/buttons/button";
import { Tooltip, TooltipContent } from "@/components/base/tooltip/tooltip";
import { Input } from "@/components/base/input/input";
import {
  SettingsCard,
  SettingsRow,
} from "@/components/application/settings/settings-rows";
import { ipc, type RelayInfo } from "@/lib/ipc";
import { listenRelay, listenSettingsChanged } from "@/lib/events";
import { useTauriEvent } from "@/hooks/use-tauri-event";
import { Switch } from "@/components/base/switch/switch";
import { cx } from "@/utils/cx";
import { useAccessSnapshot } from "./useWebAccessTask";
import { reserveRelayResult, useRelayTask, type RelayTasks } from "./useRelayTask";
import { queueSettingsEdit } from "./settings-write";

type RelayProps = {
  relayTasks: RelayTasks;
  relayUrl: string;
  relayKey: string;
  onRelayUrlChange: (url: string) => void;
  onRelayKeyChange: (key: string) => void;
  /** Connecting the relay starts the local bridge (it forwards through it),
   *  so the LAN pane re-reads its status instead of sitting on a stale
   *  已停止. */
  onInfoRefresh: () => void;
};

async function readUnattended() {
  return (await ipc.refreshAppSettings()).webRelayUnattended === true;
}

function useRelay(props: RelayProps) {
  const status = useAccessSnapshot<RelayInfo | null>(null, ipc.webRelayStatus);
  const unattended = useAccessSnapshot(false, readUnattended);
  const task = useRelayTask(props.relayTasks);
  const url = props.relayUrl.trim();
  const key = props.relayKey.trim();

  useTauriEvent(() => listenSettingsChanged(unattended.refresh));
  useTauriEvent(() => listenRelay(status.refresh));

  async function dial() {
    if (!task.mounted.current || !url || !key) return;
    const acceptResult = reserveRelayResult();
    // Native start persists the target itself. Serialize it with every
    // whole-settings editor and claim the result before releasing the queue.
    const isCurrent = await queueSettingsEdit(async () => {
      if (!task.mounted.current) return;
      await ipc.webRelayStart(url, key);
      return acceptResult();
    });
    if (!isCurrent) return;

    // Start can create the LAN bridge. Refresh its owner even if the user
    // switched back to LAN while the native command was in flight.
    props.onInfoRefresh();
    // A connection event can precede the native reply.
    if (task.mounted.current && isCurrent()) await status.refresh();
  }

  const stopRelay = () => task.run(async () => {
    // A queued disconnect remains intentional across navigation.
    await queueSettingsEdit(() => ipc.webRelayStop());
    status.publish(null);
    unattended.publish(false);
  });

  const toggleUnattended = (enabled: boolean) => task.run(async () => {
    try {
      // Finish the explicit setting edit. Only initiate a new connection
      // when the user is still on the WAN pane.
      const target = enabled ? { url, key } : undefined;
      const acceptResult = target && reserveRelayResult();
      await queueSettingsEdit(async () => {
        await ipc.webRelayUnattended(enabled, target);
        acceptResult?.();
      });
      if (!task.mounted.current) return;
      unattended.publish(enabled);
      if (enabled && !status.value) await dial();
    } catch (error) {
      // The marker may have committed even when the dial failed.
      await unattended.refresh();
      throw error;
    }
  });

  return {
    relay: status.value,
    unattended: unattended.value,
    relayBusy: task.busy,
    error: task.error ?? status.error ?? unattended.error ?? status.value?.error,
    disabled: task.busy || (!status.value && (!url || !key)),
    unattendedDisabled: task.busy || (!unattended.value && (!url || !key)),
    startRelay: () => task.run(dial),
    stopRelay,
    toggleUnattended,
  };
}

function RelayIndicator({ error, live }: { error?: string | null; live?: boolean }) {
  const { t } = useTranslation();
  // A failed stop must remain visible even with a connected snapshot.
  const relayState = error
    ? {
        dot: "bg-text-error-primary",
        text: t("settings.webRelayFailed") + ": " + error,
      }
    : live
      ? { dot: "bg-[var(--color-status-unseen)]", text: t("settings.webRelayStateLive") }
      : { dot: "bg-foreground-icon-tertiary", text: t("settings.webRelayStateIdle") };

  return (
    <Tooltip delay={150}>
      <Focusable>
        <button
          type="button"
          aria-label={relayState.text}
          className="flex size-3.5 shrink-0 cursor-help items-center justify-center"
        >
          <span className={cx("size-2 rounded-full", relayState.dot)} aria-hidden />
        </button>
      </Focusable>
      <TooltipContent className="max-w-[320px] whitespace-pre-line">
        {relayState.text}
      </TooltipContent>
    </Tooltip>
  );
}

/**
 * 中转服务: connects this desktop to the relay Worker. The address and key
 * fields stay editable by hand — a custom domain is pointed at the relay here.
 */
export function WebRelayCard(props: RelayProps) {
  const { t } = useTranslation();
  const { relayUrl, relayKey, onRelayUrlChange, onRelayKeyChange } = props;
  const {
    relay, relayBusy, unattended, error, disabled, unattendedDisabled, toggleUnattended, stopRelay, startRelay,
  } = useRelay(props);

  return (
    <SettingsCard>
      <SettingsRow
        anchor="webRelay"
        label={t("settings.webRelay")}
        labelAdornment={<RelayIndicator error={error} live={relay?.connected} />}
      >
        <div className="flex items-center gap-2">
          {/* 无人值守 sits next to the button, not in the label: it is a
              modifier of the relay, and the row has no space for a second
              line of copy. The hint carries the whole meaning.
              The Tooltip needs the Focusable wrapper: react-aria's
              TooltipTrigger only wires triggers that consume its context, and
              RAC's Switch does not. Focusable then refs the `<label>` RAC
              renders, so react-aria logs a dev-only "child must be focusable"
              warning (that label carries no tabindex — the input inside it is
              the real focus target); production builds strip the check. */}
          <Tooltip delay={150}>
            <Focusable>
              <Switch
                aria-label={t("settings.webRelayUnattended")}
                size="sm"
                shape="pill"
                isSelected={unattended}
                isDisabled={unattendedDisabled}
                onChange={(enabled) => void toggleUnattended(enabled)}
              />
            </Focusable>
            <TooltipContent className="max-w-[320px]">
              {t("settings.webRelayUnattendedHint")}
            </TooltipContent>
          </Tooltip>
          <Button
            size="small"
            variant={relay ? "secondary" : "primary"}
            disabled={disabled}
            onClick={() => void (relay ? stopRelay() : startRelay())}
          >
            {relay ? t("settings.webRelayStop") : t("settings.webRelayStart")}
          </Button>
        </div>
      </SettingsRow>
      <div className="flex w-full flex-col gap-2 pt-3 pr-3 pb-3">
        <Input
          aria-label={t("settings.webRelayUrl")}
          size="small"
          placeholder="https://ccgui-relay.<account>.workers.dev"
          value={relayUrl}
          isReadOnly={relayBusy}
          onChange={onRelayUrlChange}
        />
        <Input
          aria-label={t("settings.webRelayKey")}
          type="password"
          size="small"
          placeholder={t("settings.webRelayKeyHint")}
          value={relayKey}
          isReadOnly={relayBusy}
          onChange={onRelayKeyChange}
        />
        {/* No inline error line: the state dot's tooltip carries the full
            message, so a failure (or its disappearance on reconnect) never
            changes the card's height. */}
      </div>
    </SettingsCard>
  );
}

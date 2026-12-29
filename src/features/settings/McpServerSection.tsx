import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import Check from "lucide-react/dist/esm/icons/check";
import Copy from "lucide-react/dist/esm/icons/copy";
import { mcpToolRegistry, useRegistry } from "@ccgui/plugin-sdk";
import { Button } from "@/components/base/buttons/button";
import { Switch } from "@/components/base/switch/switch";
import { ConfirmDialog } from "@/components/dialogs";
import {
  SettingsCard,
  SettingsRow,
  SettingsSectionLabel,
} from "@/components/application/settings/settings-rows";
import { LocalOnlyNotice } from "@/components/application/settings/local-only-notice";
import { useRelativeTime } from "@/features/chat/use-relative-time";
import { useCopied } from "@/hooks/use-copied";
import { useTauriEvent } from "@/hooks/use-tauri-event";
import { ipc, type McpServerClient, type McpServerInfo } from "@/lib/ipc";
import { isWeb } from "@/lib/platform";
import { listen } from "@/lib/transport";

/** The tools the server offers, in its order (src-tauri/src/mcp_server/tools.rs). */
const TOOLS = [
  "open_pr_worktree",
  "create_worktree",
  "start_session",
  "send_message",
  "wait_session",
  "stop_session",
] as const;

/** 设置 → MCP 服务：开关、地址、凭证、一键复制配置、开放的工具、连着的应用。 */
export function McpServerSection() {
  const { t } = useTranslation();
  if (isWeb) return <LocalOnlyNotice message={t("settings.mcpServerLocalOnly")} />;
  return <McpServerPane />;
}

function ServerStatus({ server }: { server: ReturnType<typeof useMcpServer> }) {
  const { t } = useTranslation();
  const info = server.info;
  const error = server.error ?? (info && !info.running && info.startError ? startErrorText(info.startError, t) : null);
  return (
    <>
      <p className="px-3 text-body-2-regular text-text-secondary">{t("settings.mcpServerIntro")}</p>
      {error && (
        <p role="alert" className="px-3 text-body-regular text-text-error-primary">
          {t("common.error")}: {error}
        </p>
      )}
    </>
  );
}

function ServerTools() {
  const { t } = useTranslation();
  const pluginTools = useRegistry(mcpToolRegistry);
  return (
    <>
      <SettingsSectionLabel className="pt-2">{t("settings.mcpServerTools")}</SettingsSectionLabel>
      <SettingsCard>
        {TOOLS.map((tool) => (
          <ToolRow key={tool} name={tool} description={t(`settings.mcpServerTool.${tool}`)} />
        ))}
        {pluginTools.map((tool) => (
          <ToolRow
            key={tool.id}
            name={tool.name}
            description={tool.description}
            source={t("settings.mcpServerToolFromPlugin", { name: tool.pluginName })}
          />
        ))}
      </SettingsCard>
    </>
  );
}

function McpServerPane() {
  const { t } = useTranslation();
  const server = useMcpServer();
  const [confirmingRotate, setConfirmingRotate] = useState(false);
  const info = server.info;
  return (
    <div className="flex w-full flex-col gap-2">
      <ServerStatus server={server} />
      <SettingsCard>
        <SettingsRow label={t("settings.mcpServerEnable")} description={t("settings.mcpServerEnableDesc")}>
          <Switch
            size="sm"
            aria-label={t("settings.mcpServerEnable")}
            isSelected={info?.running ?? false}
            isDisabled={!info || server.busy}
            onChange={(enabled) => void server.setEnabled(enabled)}
          />
        </SettingsRow>
        {info?.running && (
          <>
            <SettingsRow label={t("settings.mcpServerUrl")}>
              <CopyField value={info.url} shown={info.url} label={t("settings.mcpServerCopyUrl")} />
            </SettingsRow>
            <SettingsRow label={t("settings.mcpServerToken")} description={t("settings.mcpServerTokenDesc")}>
              <div className="flex items-center gap-2">
                <CopyField
                  value={info.token}
                  shown={`••••••••${info.token.slice(-4)}`}
                  label={t("settings.mcpServerCopyToken")}
                />
                <Button
                  size="small"
                  variant="secondary"
                  disabled={server.busy}
                  onClick={() => setConfirmingRotate(true)}
                >
                  {t("settings.mcpServerRotate")}
                </Button>
              </div>
            </SettingsRow>
            <SettingsRow label={t("settings.mcpServerConfig")} description={t("settings.mcpServerConfigDesc")}>
              <CopyConfigButton info={info} />
            </SettingsRow>
          </>
        )}
      </SettingsCard>
      {info?.running && (
        <>
          <ServerTools />
          <SettingsSectionLabel className="pt-2">{t("settings.mcpServerClients")}</SettingsSectionLabel>
          <SettingsCard>
            {info.clients.length === 0 ? (
              <p className="py-3 pr-3 text-body-2-regular text-text-secondary">{t("settings.mcpServerNoClients")}</p>
            ) : (
              info.clients.map((client) => <ClientRow key={client.name} client={client} />)
            )}
          </SettingsCard>
          <p className="px-3 text-body-2-regular text-text-secondary">{t("settings.mcpServerFootnote")}</p>
        </>
      )}
      {confirmingRotate && (
        <ConfirmDialog
          danger
          message={t("settings.mcpServerRotateConfirm")}
          confirmLabel={t("settings.mcpServerRotate")}
          onCancel={() => setConfirmingRotate(false)}
          onConfirm={() => {
            setConfirmingRotate(false);
            void server.rotate();
          }}
        />
      )}
    </div>
  );
}

function ClientRow({ client }: { client: McpServerClient }) {
  const { t } = useTranslation();
  const time = useRelativeTime(client.lastSeenAt);
  return (
    <SettingsRow
      label={client.version ? `${client.name} ${client.version}` : client.name}
      description={t("settings.mcpServerClientSeen", { time })}
    />
  );
}

function ToolRow({ name, description, source }: { name: string; description: string; source?: string }) {
  return (
    <div className="flex w-full flex-col gap-0.5 border-b border-separator-border py-2.5 pr-2.5 last:border-b-0">
      <code className="font-mono text-body-2-medium text-text-primary">{name}</code>
      <p className="text-body-2-regular text-text-secondary">{description}</p>
      {source && <p className="text-body-2-regular text-text-tertiary">{source}</p>}
    </div>
  );
}

function useMcpServer() {
  const { t } = useTranslation();
  const [info, setInfo] = useState<McpServerInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(() => {
    void ipc
      .mcpServerStatus()
      .then(setInfo)
      .catch((cause: unknown) => setError(String(cause)));
  }, []);

  useEffect(refresh, [refresh]);
  // A client connecting changes the 连着的应用 list.
  useTauriEvent(() => listen("mcp-server://changed", refresh));

  const run = useCallback(
    async (action: () => Promise<McpServerInfo>) => {
      setBusy(true);
      setError(null);
      try {
        setInfo(await action());
      } catch (cause) {
        setError(startErrorText(String(cause), t));
      } finally {
        setBusy(false);
      }
    },
    [t],
  );

  return {
    info,
    busy,
    error,
    setEnabled: (enabled: boolean) => run(() => ipc.mcpServerSetEnabled(enabled)),
    rotate: () => run(() => ipc.mcpServerRotateToken()),
  };
}

function startErrorText(message: string, t: TFunction): string {
  return message.includes("port_in_use") ? t("settings.mcpServerPortInUse") : message;
}

/** The mcpServers entry other apps paste; the key `ccgui` is what Nengyong
 *  Bot's connector directory matches its CC GUI entry by. */
export function mcpServerConfig(info: Pick<McpServerInfo, "url" | "token">): string {
  const entry = { type: "http", url: info.url, headers: { Authorization: `Bearer ${info.token}` } };
  return JSON.stringify({ mcpServers: { ccgui: entry } }, null, 2);
}

function CopyConfigButton({ info }: { info: McpServerInfo }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();
  return (
    <Button size="small" variant="primary" onClick={() => copy(mcpServerConfig(info))}>
      {copied ? <Check className="size-3.5" aria-hidden /> : <Copy className="size-3.5" aria-hidden />}
      {copied ? t("common.copied") : t("settings.mcpServerCopyConfig")}
    </Button>
  );
}

function CopyField({ value, shown, label }: { value: string; shown: string; label: string }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();
  const name = copied ? t("common.copied") : label;
  return (
    <div className="flex h-8 items-center gap-1 rounded-2lg bg-background-tertiary-default pr-1 pl-2">
      <span className="font-mono text-body-2-regular text-text-primary">{shown}</span>
      <button
        type="button"
        aria-label={name}
        title={name}
        onClick={() => copy(value)}
        className="flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg text-foreground-icon-secondary transition-colors hover:bg-background-secondary-hover hover:text-foreground-icon-primary"
      >
        {copied ? (
          <Check className="size-4 text-notification-success-foreground" aria-hidden />
        ) : (
          <Copy className="size-4" aria-hidden />
        )}
      </button>
    </div>
  );
}

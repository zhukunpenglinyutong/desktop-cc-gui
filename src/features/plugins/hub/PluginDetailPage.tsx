import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import ArrowLeft from "lucide-react/dist/esm/icons/arrow-left";
import Download from "lucide-react/dist/esm/icons/download";
import Loader2 from "lucide-react/dist/esm/icons/loader-2";
import Settings2 from "lucide-react/dist/esm/icons/settings-2";
import Trash2 from "lucide-react/dist/esm/icons/trash-2";
import { Button } from "@/components/base/buttons/button";
import { CenteredSpinner } from "@/components/base/empty-state";
import { ConfirmDialog } from "@/components/dialogs";
import { isWeb } from "@/lib/platform";
import {
  ipc,
  type MarketPlugin,
  type PluginInfo,
  type PluginUpdate,
} from "@/lib/ipc";
import { formatInstallCount } from "./install-count";
import { PluginAvatar } from "./PluginAvatar";
import { usePluginArtwork } from "./artwork";
import { PluginReadme } from "./PluginReadme";
import { PluginScreenshotCarousel } from "./PluginScreenshotCarousel";
import { pluginDetailModel, type PluginDetailModel } from "./plugin-detail-model";
import { PluginDetailRail } from "./PluginDetailRail";
import { usePluginSettingsKey } from "./use-plugin-settings-key";
import { usePluginsStore } from "../manager/usePlugins";
import { useMarketplaceStore } from "../marketplace/store";
import {
  PluginTranslateMenu,
  PluginTranslationNotice,
  useMarketSummarySource,
  useReadmeTranslation,
  useSummaryView,
  type SummaryView,
} from "./translation/PluginTranslateControl";
import type { ReadmeTranslation, SummarySource } from "./translation/store";

const BADGE =
  "rounded-md bg-background-secondary-default px-1.5 py-0.5 text-xs text-text-secondary";
const BADGE_OK = "rounded-md bg-status-lime-background px-1.5 py-0.5 text-xs text-status-lime-text";

/** Progress placeholder that keeps the medium Button's height while it runs. */
const INSTALLING_BUTTON =
  "flex h-9 items-center gap-1.5 rounded-2lg border border-border-button-default bg-background-primary-default px-2.5 text-body-medium whitespace-nowrap text-text-tertiary";

type ReadmeState =
  | { status: "idle" }
  | { status: "loading" }
  | { status: "ready"; markdown: string }
  | { status: "error" };

/** Long-form intro lives on the repo, so it is fetched per detail open (the
 *  backend caches for an hour and answers instantly after the first hit). */
function useMarketReadme(entry?: MarketPlugin): ReadmeState {
  const [state, setState] = useState<ReadmeState>({ status: "idle" });
  const id = entry?.id;
  useEffect(() => {
    if (!id) {
      setState({ status: "idle" });
      return;
    }
    let cancelled = false;
    setState({ status: "loading" });
    ipc
      .pluginFetchMarketReadme(id)
      .then((markdown) => {
        if (!cancelled) setState({ status: "ready", markdown });
      })
      .catch(() => {
        if (!cancelled) setState({ status: "error" });
      });
    return () => {
      cancelled = true;
    };
  }, [id]);
  return state;
}

type InstallProgress = { id: string; done: number; total: number } | null;

interface PluginDetailProps {
  id: string;
  entry?: MarketPlugin;
  installed?: PluginInfo;
  onClose: () => void;
}

function usePluginDetail({ id, entry, installed, onClose }: PluginDetailProps) {
  const install = useMarketplaceStore((s) => s.install);
  const installing = useMarketplaceStore((s) => (s.installing?.id === id ? s.installing : null));
  const update = useMarketplaceStore((s) => s.updates.find((u) => u.id === id));
  const uninstall = usePluginsStore((s) => s.uninstall);
  const settingsKey = usePluginSettingsKey(id);
  const readme = useMarketReadme(entry);
  const [confirming, setConfirming] = useState(false);

  const model = pluginDetailModel(id, entry, installed);
  // 翻译的原文：市场插件用索引里的名称/简介（与列表行共用同一份译文），
  // 本地插件用清单。README 加载中/拉取失败时是 undefined（未知），不在市场
  // 里的插件没有 README，记为 null。
  const summary = useMarketSummarySource(
    id,
    entry
      ? { name: entry.name, description: entry.description ?? "" }
      : { name: model.name, description: model.description },
  );
  const view = useSummaryView(id, summary);
  const readmeSource = readme.status === "ready" ? readme.markdown : entry ? undefined : null;
  const readmeTranslation = useReadmeTranslation(id);
  // Market-first artwork, with the installed manifest as the fallback for
  // plugins the index does not carry (locally developed ones).
  const artwork = usePluginArtwork(entry, installed);
  const installPct =
    installing && installing.total > 0
      ? Math.round((installing.done / installing.total) * 100)
      : null;

  const openSettings = () => {
    if (!settingsKey) return;
    onClose();
    window.location.hash = `#/settings?page=${encodeURIComponent(settingsKey)}`;
  };

  return {
    model, artwork, readme, readmeTranslation, confirming, setConfirming, uninstall,
    header: {
      id, model, icon: artwork.icon, entry, installed, installing, installPct, update, settingsKey,
      onInstall: () => void install(id),
      onOpenSettings: openSettings,
      onRequestUninstall: () => setConfirming(true),
      translation: { summary, view, readme: readmeSource, readmeTranslation, fetchReadme: !!entry },
    },
  };
}

/**
 * Full-page plugin detail (plan A layout): actions sit on the title row, the
 * long-form content owns the left column, and the metadata/permissions/links
 * rail is sticky on the right so it survives a README scroll.
 */
export function PluginDetailPage(props: PluginDetailProps) {
  // README fetches, gallery state and the confirmation all belong to one plugin.
  return <PluginDetailContent key={props.id} {...props} />;
}

function PluginDetailContent(props: PluginDetailProps) {
  const { t } = useTranslation();
  const { entry, installed, onClose } = props;
  const { model, artwork, readme, readmeTranslation, confirming, setConfirming, uninstall, header } =
    usePluginDetail(props);
  return (
    <div className="flex h-full min-h-0 w-full flex-col overflow-hidden bg-background-primary-default">
      <div className="flex h-12 shrink-0 items-center gap-2 border-b border-separator-border px-4">
        <button
          type="button"
          onClick={onClose}
          className="flex cursor-pointer items-center gap-1.5 rounded-lg px-2 py-1.5 text-body-2-medium text-text-secondary transition-colors hover:bg-background-primary-hover hover:text-text-primary"
        >
          <ArrowLeft className="size-4" aria-hidden />
          {t("plugins.hub.backToList")}
        </button>
        <span className="min-w-0 truncate text-body-2-regular text-text-tertiary">
          {t("plugins.hub.title")} / {model.name}
        </span>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex w-full max-w-[1080px] flex-col gap-6 px-6 py-6">
          <PluginDetailHeader {...header} />

          <div className="grid grid-cols-1 gap-x-8 gap-y-6 lg:grid-cols-[minmax(0,1fr)_272px]">
            <div className="flex min-w-0 flex-col gap-6">
              <PluginScreenshotCarousel images={artwork.screenshots} name={model.name} />
              {readmeTranslation ? (
                // 译文 README 走同一个渲染器（同一套清洗与相对链接解析）；
                // README 拉取失败时缓存里的译文照样可看。
                <PluginReadme markdown={readmeTranslation.text} repo={model.repo ?? ""} />
              ) : (
                <>
                  {readme.status === "loading" && <CenteredSpinner className="py-8" />}
                  {readme.status === "ready" && (
                    <PluginReadme markdown={readme.markdown} repo={model.repo ?? ""} />
                  )}
                </>
              )}
              {readme.status === "error" && !readmeTranslation && (
                <p className="text-body-2-regular text-text-tertiary">
                  {t("plugins.hub.readmeUnavailable")}
                </p>
              )}
              {!installed && entry && (
                <p className="text-body-2-regular text-text-tertiary">
                  {t("plugins.market.hint")}
                </p>
              )}
            </div>

            <PluginDetailRail model={model} installed={installed} />
          </div>
        </div>
      </div>

      {confirming && installed && (
        <ConfirmDialog
          danger
          message={t("plugins.uninstallConfirm", { name: model.name })}
          onCancel={() => setConfirming(false)}
          onConfirm={() => {
            setConfirming(false);
            onClose();
            void uninstall(installed, false);
          }}
        />
      )}
    </div>
  );
}

function DetailBadges({ model, installed }: { model: PluginDetailModel; installed?: PluginInfo }) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-wrap items-center gap-2">
      {model.version && <span className={BADGE}>v{model.version}</span>}
      {model.tier && (
        <span className={BADGE}>
          {t(
            model.tier === "declarative"
              ? "plugins.hub.tierDeclarative"
              : "plugins.hub.tierJs",
          )}
        </span>
      )}
      {installed && <span className={BADGE_OK}>{t("plugins.hub.installed")}</span>}
      {model.downloads != null && (
        <span className={BADGE}>
          {t("plugins.hub.downloadsShort", { n: formatInstallCount(model.downloads) })}
        </span>
      )}
    </div>
  );
}

/** Title row: avatar, name/description/badges and the action cluster. */
function PluginDetailHeader({
  id,
  model,
  icon,
  entry,
  installed,
  installing,
  installPct,
  update,
  settingsKey,
  onInstall,
  onOpenSettings,
  onRequestUninstall,
  translation,
}: {
  id: string;
  model: PluginDetailModel;
  icon: string | null;
  entry?: MarketPlugin;
  installed?: PluginInfo;
  installing: InstallProgress;
  installPct: number | null;
  update: PluginUpdate | undefined;
  settingsKey: string | null;
  onInstall: () => void;
  onOpenSettings: () => void;
  onRequestUninstall: () => void;
  translation: {
    summary: SummarySource;
    view: SummaryView;
    readme: string | null | undefined;
    readmeTranslation: ReadmeTranslation | null;
    fetchReadme: boolean;
  };
}) {
  const translated = translation.view.translation;
  const name = translated ? translation.view.name : model.name;
  const description = translated ? translation.view.description : model.description;
  return (
    <header className="flex flex-wrap items-start gap-4">
      <PluginAvatar id={id} name={model.name} src={icon} size={56} />
      <div className="flex min-w-0 flex-1 flex-col gap-2">
        <h2
          title={translated ? model.name : undefined}
          className="text-title-3-medium text-text-primary"
        >
          {name}
        </h2>
        <PluginTranslationNotice
          pluginId={id}
          summary={translation.summary}
          view={translation.view}
          readme={translation.readme}
          readmeTranslation={translation.readmeTranslation}
          fetchReadme={translation.fetchReadme}
        />
        {description && (
          <p className="max-w-2xl text-body-2-regular text-text-secondary">{description}</p>
        )}
        <DetailBadges model={model} installed={installed} />
      </div>

      <PluginHeaderActions
        translateMenu={
          <PluginTranslateMenu
            pluginId={id}
            summary={translation.summary}
            readme={translation.readme}
            fetchReadme={translation.fetchReadme}
            variant="button"
          />
        }
        entry={entry}
        installed={installed}
        installing={installing}
        installPct={installPct}
        update={update}
        settingsKey={settingsKey}
        onInstall={onInstall}
        onOpenSettings={onOpenSettings}
        onRequestUninstall={onRequestUninstall}
      />
    </header>
  );
}

/** Install / update / settings / uninstall cluster on the title row. */
function PluginHeaderActions({
  translateMenu,
  entry,
  installed,
  installing,
  installPct,
  update,
  settingsKey,
  onInstall,
  onOpenSettings,
  onRequestUninstall,
}: {
  translateMenu: React.ReactNode;
  entry?: MarketPlugin;
  installed?: PluginInfo;
  installing: InstallProgress;
  installPct: number | null;
  update: PluginUpdate | undefined;
  settingsKey: string | null;
  onInstall: () => void;
  onOpenSettings: () => void;
  onRequestUninstall: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-2 pt-1">
      {translateMenu}
      {installing ? (
        <button type="button" disabled className={INSTALLING_BUTTON}>
          <Loader2 className="size-4 animate-spin" aria-hidden />
          {installPct != null
            ? t("plugins.installingPct", { pct: installPct })
            : t("plugins.installing")}
        </button>
      ) : entry && !installed ? (
        <Button
          variant="primary"
          leadingIcon={Download}
          disabled={isWeb}
          title={isWeb ? t("plugins.market.desktopOnly") : undefined}
          onClick={onInstall}
        >
          {t("plugins.hub.install")}
        </Button>
      ) : null}
      {entry && update && (
        <Button
          variant="primary"
          leadingIcon={Download}
          disabled={!!installing || isWeb}
          title={isWeb ? t("plugins.market.desktopOnly") : undefined}
          onClick={onInstall}
        >
          {t("plugins.hub.updateTo", { version: update.latestVersion })}
        </Button>
      )}
      {installed && settingsKey && (
        <Button variant="secondary" leadingIcon={Settings2} onClick={onOpenSettings}>
          {t("plugins.hub.openSettings")}
        </Button>
      )}
      {installed && installed.source !== "builtin" && (
        <Button
          variant="danger"
          leadingIcon={Trash2}
          disabled={isWeb}
          title={isWeb ? t("plugins.market.desktopOnly") : undefined}
          onClick={onRequestUninstall}
        >
          {t("plugins.uninstall")}
        </Button>
      )}
    </div>
  );
}

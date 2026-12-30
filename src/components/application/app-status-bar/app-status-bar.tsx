import { Fragment, useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { getAppVersion, isWeb } from "@/lib/platform";
import Activity from "lucide-react/dist/esm/icons/activity";
import Minus from "lucide-react/dist/esm/icons/minus";
import Plus from "lucide-react/dist/esm/icons/plus";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import { ActionFeedbackIcon, useRunningFeedback } from "@/components/base/action-feedback";
import { ipc, type AppMetrics } from "@/lib/ipc";
import { getPerformancePreference, subscribePerformancePreference } from "@/lib/performance-preference";
import { listenScanProgress, type ScanProgress } from "@/lib/events";
import { useTauriEvent } from "@/hooks/use-tauri-event";
import { cx } from "@/utils/cx";
import { compareByOrder, pluginIdFromRegistryKey, statusBarRegistry, useRegistry, type StatusBarItemDef } from "@ccgui/plugin-sdk";
import { PluginBoundary } from "@/features/plugins/boundary/PluginBoundary";
import { dismissCenterSurfaces } from "@/features/chat/center-surfaces";
import { useReleaseNotesTabStore } from "@/features/update/notes-tab";
import { registerShortcutHandler } from "@/features/shortcuts/runtime";
import { PerformanceDiagnosticsDialog } from "@/features/settings/PerformanceDiagnostics";

import { applyZoom, changeZoom, onZoomChange, readZoomPct, ZOOM_STEP } from "@/lib/zoom";

const METRICS_POLL_MS = 3000;

function formatMb(bytes: number): number {
  return Math.round(bytes / (1024 * 1024));
}

const iconButton =
  "flex size-5 cursor-pointer items-center justify-center rounded text-foreground-icon-tertiary transition-colors hover:bg-background-tertiary-hover hover:text-foreground-icon-secondary";

function useStatusBarZoom() {
  const [zoomPct, setZoomPct] = useState(readZoomPct);
  // Re-apply the persisted zoom on startup; Tauri does not restore it.
  useEffect(() => applyZoom(readZoomPct()), []);

  // Follow zoom changes from every entry point (shortcuts below, Settings →
  // 通用 → 外观 → 界面缩放) so the percent label never goes stale.
  useEffect(() => onZoomChange(setZoomPct), []);
  // Zoom keys live in the shortcut runtime (defaults ⌘= / ⌘- / ⌘0,
  // configurable in Settings → Shortcuts). Web mode skips registration:
  // browsers own ⌘± natively. readZoomPct() keeps handlers stale-free.
  useEffect(() => {
    if (isWeb) return;
    const unIn = registerShortcutHandler("zoomIn", () => changeZoom(readZoomPct() + ZOOM_STEP));
    const unOut = registerShortcutHandler("zoomOut", () => changeZoom(readZoomPct() - ZOOM_STEP));
    const unReset = registerShortcutHandler("zoomReset", () => changeZoom(100));
    return () => {
      unIn();
      unOut();
      unReset();
    };
  }, []);
  return zoomPct;
}

function useVersion() {
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    void getAppVersion().then((v) => {
      if (!cancelled && v) setVersion(v);
    });
    return () => { cancelled = true; };
  }, []);
  return version;
}

function useAppMetrics() {
  const enabled = useSyncExternalStore(subscribePerformancePreference, getPerformancePreference);
  const [metrics, setMetrics] = useState<AppMetrics | null>(null);
  useEffect(() => {
    if (!enabled) {
      setMetrics(null);
      return;
    }
    let cancelled = false;
    let polling = false;
    const poll = () => {
      // Skip ticks while the window is hidden (background tab / minimized):
      // the numbers are invisible anyway, so polling then is pure waste.
      if (document.hidden || polling) return;
      polling = true;
      ipc
        .appMetrics()
        .then((m) => {
          if (!cancelled) setMetrics(m);
        })
        .catch(() => { if (!cancelled) setMetrics(null); })
        .finally(() => { polling = false; });
    };
    void poll();
    const timer = setInterval(poll, METRICS_POLL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [enabled]);
  return enabled ? metrics : null;
}

function useSessionSync() {
  const [sync, setSync] = useState<ScanProgress | null>(null);
  useTauriEvent(() => listenScanProgress(setSync));

  const syncPct = sync && sync.total > 0 ? Math.round((sync.done / sync.total) * 100) : 0;
  const syncing = !!sync && !sync.finished;
  // Spin while the rescan runs, check when it reports finished (same feedback
  // as the git panel's refresh).
  const syncFeedback = useRunningFeedback(syncing);
  const triggerSync = useCallback(() => {
    void ipc.rescanSessions().catch(() => {});
  }, []);
  return { sync, syncPct, syncing, syncFeedback, triggerSync };
}

function PluginChips({ items, leadingSeparator = false }: {
  items: StatusBarItemDef[];
  leadingSeparator?: boolean;
}) {
  return [...items].sort(compareByOrder).map((def, i) => {
    const pluginId = pluginIdFromRegistryKey(def.id);
    const Chip = def.component;
    return (
      <Fragment key={def.id}>
        {(leadingSeparator || i > 0) && <span className="text-text-disabled">·</span>}
        <PluginBoundary pluginId={pluginId}>
          <Chip />
        </PluginBoundary>
      </Fragment>
    );
  });
}

function PerformanceButton({ metrics, onOpen }: { metrics: AppMetrics | null; onOpen: () => void }) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      onClick={onOpen}
      aria-label={t("diagnostics.open")}
      className="flex cursor-pointer items-center gap-1 rounded transition-colors hover:bg-background-tertiary-hover focus-visible:outline focus-visible:outline-2 focus-visible:outline-border-focus-ring"
      title={
        metrics
          ? t("statusbar.perfDetail", {
              mb: formatMb(metrics.memoryBytes),
              cpu: metrics.cpuPercent.toFixed(1),
            })
          : undefined
      }
    >
      <Activity className="size-3.5 shrink-0 text-foreground-icon-tertiary" aria-hidden />
      <span className="whitespace-nowrap">
        {t("statusbar.performance")}
        {metrics ? ` ${formatMb(metrics.memoryBytes)} MB` : ""}
      </span>
    </button>
  );
}

function ZoomControls({ zoomPct }: { zoomPct: number }) {
  const { t } = useTranslation();
  return (
    <span className="flex items-center gap-1">
      <button
        type="button"
        aria-label={t("statusbar.zoomOut")}
        title={t("statusbar.zoomOut")}
        className={iconButton}
        onClick={() => changeZoom(zoomPct - ZOOM_STEP)}
      >
        <Minus className="size-3.5" aria-hidden />
      </button>
      <button
        type="button"
        aria-label={t("statusbar.resetZoom")}
        title={t("statusbar.resetZoom")}
        className="min-w-9 cursor-pointer rounded text-center transition-colors hover:text-text-secondary"
        onClick={() => changeZoom(100)}
      >
        {zoomPct}%
      </button>
      <button
        type="button"
        aria-label={t("statusbar.zoomIn")}
        title={t("statusbar.zoomIn")}
        className={iconButton}
        onClick={() => changeZoom(zoomPct + ZOOM_STEP)}
      >
        <Plus className="size-3.5" aria-hidden />
      </button>
    </span>
  );
}

function SyncControls({ sync, syncPct, syncing, syncFeedback, triggerSync }: ReturnType<typeof useSessionSync>) {
  const { t } = useTranslation();
  return (
    <>
      <button
        type="button"
        aria-label={t("statusbar.syncNow")}
        title={t("statusbar.syncNow")}
        disabled={syncing}
        className={cx(iconButton, syncing && "cursor-default opacity-60")}
        onClick={triggerSync}
      >
        <ActionFeedbackIcon
          icon={RefreshCw}
          feedback={syncFeedback}
          spin
          iconClassName="size-3.5"
        />
      </button>

      {sync && (
        <>
          <span className="text-text-disabled">·</span>
          <span
            className={cx(
              "whitespace-nowrap",
              sync.finished ? "text-text-tertiary" : "text-notification-success-foreground",
            )}
          >
            {sync.finished
              ? t("statusbar.synced")
              : t("statusbar.syncing", { pct: syncPct, done: sync.done, total: sync.total })}
          </span>
        </>
      )}
    </>
  );
}

function VersionButton({ version }: { version: string }) {
  const { t } = useTranslation();
  return (
    <>
      <span className="text-text-disabled">·</span>
      <button
        type="button"
        aria-label={t("changelog.title")}
        title={t("commands.openReleaseNotes")}
        className="shrink-0 cursor-pointer rounded px-1 transition-colors hover:bg-background-tertiary-hover hover:text-text-secondary"
        // 版本号打开版本更新页签：先清掉其他中心面（同插件入口），再打开/
        // 聚焦更新说明页签（版本历史翻页入口已随弹窗下线，见
        // ReleaseNotesPane）。
        onClick={() => {
          dismissCenterSurfaces();
          useReleaseNotesTabStore.getState().openTab();
        }}
      >
        v{version}
      </button>
    </>
  );
}

/**
 * App-wide bottom chrome: performance, zoom, history-sync status, version.
 *
 * The builtin items stay hand-wired here and are intentionally NOT migrated
 * into statusBarRegistry: they are deeply coupled to ipc/listen hooks, so
 * registration would buy little. The registry is the plugin extension point
 * (plan §4.2 #8): entries registered via ctx.ui.registerStatusBarItem render
 * after the sync status, before the version, each inside a PluginBoundary.
 * zone:"start" entries (SDK 0.3.8) render left-aligned ahead of the cluster.
 */
export function AppStatusBar() {
  const [showDiagnostics, setShowDiagnostics] = useState(false);
  const pluginItems = useRegistry(statusBarRegistry);
  // zone (SDK 0.3.8): "start" chips render left-aligned ahead of the
  // builtin cluster; everything else keeps the legacy right-side slot.
  const startItems = pluginItems.filter((def) => def.zone === "start");
  const endItems = pluginItems.filter((def) => def.zone !== "start");

  const zoomPct = useStatusBarZoom();
  const version = useVersion();
  const metrics = useAppMetrics();
  const sessionSync = useSessionSync();

  return (
    <div
      className="flex h-7 shrink-0 items-center justify-end border-t border-separator-border bg-background-primary-default px-3 text-caption-1-medium text-text-tertiary select-none max-md:hidden"
    >
      {startItems.length > 0 && (
        <div className="me-auto flex min-w-0 items-center gap-3">
          <PluginChips items={startItems} />
        </div>
      )}
      <div className="flex min-w-0 items-center gap-3">
        <PerformanceButton metrics={metrics} onOpen={() => setShowDiagnostics(true)} />
        <span className="text-text-disabled">·</span>

        {/* Zoom drives the native webview; browsers zoom natively. */}
        {!isWeb && <ZoomControls zoomPct={zoomPct} />}

        <span className="text-text-disabled">·</span>
        <SyncControls {...sessionSync} />
        <PluginChips items={endItems} leadingSeparator />
        {version && <VersionButton version={version} />}
        {showDiagnostics && <PerformanceDiagnosticsDialog onClose={() => setShowDiagnostics(false)} />}
      </div>
    </div>
  );
}

import { useTranslation } from "react-i18next";
import PanelRightClose from "lucide-react/dist/esm/icons/panel-right-close";
import PanelRightOpen from "lucide-react/dist/esm/icons/panel-right-open";
import { PillTab, PillTabList } from "@/components/base/tabs/pill-tab";
import { HeaderOpenActions } from "@/features/open-app/HeaderOpenActions";
import { LaunchScriptActions } from "@/features/launch-script/LaunchScriptActions";
import { pluginPanelTabIcon } from "@/features/plugins/hub/PluginPanelTabIcon";
import { cx } from "@/utils/cx";
import { PANEL_TOGGLE_CLASSES } from "./panel-toggle-classes";
import { resolveActivePanelTab, useSortedPanelTabs } from "./use-panel-tabs";

/** Tab-strip actions slot: the open-in-app cluster plus the side panel's
 * titlebar header (files/changes pills and collapse toggles). */
export function ChatPanelHeader({
  workspacePath,
  panelTab,
  onPanelTabChange,
  panelCollapsed,
  onTogglePanelCollapsed,
  panelWidth,
  panelHeaderRef,
  dragging,
}: {
  workspacePath: string;
  panelTab: string;
  onPanelTabChange: (tab: string) => void;
  panelCollapsed: boolean;
  onTogglePanelCollapsed: () => void;
  panelWidth: number;
  panelHeaderRef: React.RefObject<HTMLDivElement>;
  dragging: "sidebar" | "panel" | null;
}) {
  const { t } = useTranslation();
  // Builtin tabs (files/changes) register at module scope in ./panel-tabs;
  // plugin tabs arrive via ctx.ui.registerPanelTab (plan §4.2 #4).
  const panelTabs = useSortedPanelTabs();
  // Persisted tab may point at an unloaded plugin tab; fall back to the
  // first tab (read-side only, see resolveActivePanelTab).
  const activeTab = resolveActivePanelTab(panelTabs, panelTab);
  // One toggle for both directions; labels/icons follow the collapsed state.
  const toggleLabel = t(
    panelCollapsed ? "openApp.expandPanel" : "openApp.collapsePanel",
  );
  return (
    // The first track can shrink down to More (size-7 + px-1.5). The
    // toggle and the live panel width take precedence over shortcuts.
    <div className="grid h-full min-w-0 grid-cols-[minmax(2.5rem,1fr)_auto_auto] items-center">
      <div className="flex min-w-0 items-center">
        <LaunchScriptActions key={workspacePath} workspacePath={workspacePath}>
          {(overflowScripts) => (
            <HeaderOpenActions workspacePath={workspacePath} overflowScripts={overflowScripts} />
          )}
        </LaunchScriptActions>
      </div>
      {
        // Deliberately outside the xl-gated chrome below: that wrapper is
        // display:none on narrow windows, and the toggle used to vanish with
        // it, leaving no way to bring the panel back without resizing the
        // window. Rendered before the chrome so the chrome keeps its
        // flush-right edge and its border stays continuous with the panel's.
      }
      <button
        type="button"
        title={toggleLabel}
        aria-label={toggleLabel}
        onClick={onTogglePanelCollapsed}
        className={cx(PANEL_TOGGLE_CLASSES, "mx-1.5")}
      >
        {panelCollapsed ? (
          <PanelRightOpen className="size-3.5" aria-hidden />
        ) : (
          <PanelRightClose className="size-3.5" aria-hidden />
        )}
      </button>
      {
        // Panel chrome (tab pills) lives in the titlebar: same width as the
        // panel below, border-l continuing the panel's left edge. Always
        // mounted so width animates in sync with the panel; stays put in
        // changes mode so its pills remain reachable.
      }
      <div
        className="hidden h-full min-w-0 items-center xl:flex"
        {...(panelCollapsed ? { inert: "" } : {})}
      >
        <div
          ref={panelHeaderRef}
          className={cx(
            "flex h-full min-w-0 items-center overflow-hidden",
            // Width is mutated imperatively during panel drags.
            !dragging &&
              "transition-[width] duration-200 ease-out motion-reduce:transition-none",
          )}
          style={{ width: panelCollapsed ? 0 : panelWidth }}
        >
          <div
            className="scrollbar-none flex h-full w-full min-w-0 items-center gap-2 overflow-x-auto px-3"
          >
            <PillTabList className="shrink-0">
              {panelTabs.map((tab) => {
                // Plugin pills are icon-only: their labels are plugin-supplied
                // and the strip is tight. `title` carries the label for hover
                // and assistive tech; builtin files/changes keep icon+label.
                const isPluginTab = tab.id.startsWith("plugin:");
                return (
                  <PillTab
                    key={tab.id}
                    icon={isPluginTab ? pluginPanelTabIcon(tab) : tab.icon}
                    isSelected={activeTab === tab.id}
                    onSelect={() => onPanelTabChange(tab.id)}
                    title={isPluginTab ? tab.label() : undefined}
                  >
                    {isPluginTab ? undefined : tab.label()}
                  </PillTab>
                );
              })}
            </PillTabList>
          </div>
        </div>
      </div>
    </div>
  );
}

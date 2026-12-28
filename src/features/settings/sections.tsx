import { lazy, Suspense, type ComponentType } from "react";
import { useTranslation } from "react-i18next";
import Settings from "lucide-react/dist/esm/icons/settings";
import PawPrint from "lucide-react/dist/esm/icons/paw-print";
import Keyboard from "lucide-react/dist/esm/icons/keyboard";
import Globe from "lucide-react/dist/esm/icons/globe";
import FolderSymlink from "lucide-react/dist/esm/icons/folder-symlink";
import Archive from "lucide-react/dist/esm/icons/archive";
import Info from "lucide-react/dist/esm/icons/info";
import Activity from "lucide-react/dist/esm/icons/activity";
import FlaskConical from "lucide-react/dist/esm/icons/flask-conical";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import Bot from "lucide-react/dist/esm/icons/bot";
import FileText from "lucide-react/dist/esm/icons/file-text";
import Smartphone from "lucide-react/dist/esm/icons/smartphone";
import Sparkles from "lucide-react/dist/esm/icons/sparkles";
import Plug from "lucide-react/dist/esm/icons/plug";
import Cable from "lucide-react/dist/esm/icons/cable";
import Languages from "lucide-react/dist/esm/icons/languages";
// 电脑操控入口：暂时隐藏，恢复时取消注释。
// import MousePointer2 from "lucide-react/dist/esm/icons/mouse-pointer-2";
import i18n from "@/lib/i18n";
import type { SettingsNavItem } from "@/components/application/settings/settings-shell";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { settingsRegistry, type SettingsSectionDef } from "@ccgui/plugin-sdk";
import { cx } from "@/utils/cx";
import { GeneralSection } from "./GeneralSection";
import { McpServerSection } from "./McpServerSection";
import { PetSection } from "./PetSection";
import { ProxySection } from "./ProxySection";
import { WorkspacesSection } from "./WorkspacesSection";
import { ArchivedSessionsSection } from "./ArchivedSessionsSection";
import { BotsPane } from "./agents-prompts/BotsPane";
import { PromptsPane } from "./agents-prompts/PromptsPane";
import { CliConfigSection } from "./CliConfigSection";
import { AboutSection } from "./AboutSection";
import { PerformanceDiagnosticsSection } from "./PerformanceDiagnostics";
import { BetaFeaturesSection } from "./BetaFeaturesSection";
import { UpdateSection } from "./UpdateSection";
import { WebAccessSection } from "./WebAccessSection";
import { ShortcutsSection } from "@/features/shortcuts/ShortcutsSection";
import { TRANSLATION_SETTINGS_PAGE } from "@/features/plugins/hub/translation/execution-view";
import { PluginTranslationSection } from "./PluginTranslationSection";
import { ENGINE_IDS, type EngineId } from "./providers";
import { builtinSearchEntries } from "./builtin-search";
import { registerSettingsSearchEntries } from "./settings-search";

/**
 * Builtin settings sections, registered through the same extension-point
 * registry plugins use (plan §4.2 #1 — the settings page is the dogfood
 * surface). Module-scope side effect, imported once by SettingsPage; the
 * registry's upsert semantics make HMR re-runs harmless.
 */

/** Nav-rail mark for one CLI engine, rendered on the rail's own icon grid
 *  (16px, same box as the lucide icons in every other row): brand marks are
 *  full-bleed artwork, so a larger box made them read a size bigger than the
 *  lucide rows *and* pushed the CLI labels 4px right of every other label.
 *  The dsh mark is an <img> with an intrinsic px size, so the box has to be
 *  pinned here rather than left to the shell's size class. The rail colors
 *  every icon foreground-icon-secondary (gray); the monochrome brand glyphs
 *  (kimi/grok/codex/pi follow currentColor) read as disabled at that shade,
 *  so bump them to icon-primary. Image and gradient marks (claude/dsh/omp)
 *  carry their own colors and ignore the text color either way. */
const engineNavIcon = (engine: EngineId): SettingsNavItem["icon"] => {
  const EngineNavIcon = ({ className }: { className?: string }) => (
    <EngineIcon engine={engine} size={16} className={cx(className, "text-foreground-icon-primary")} />
  );
  return EngineNavIcon;
};

function registerPage(
  key: string,
  group: SettingsSectionDef["group"],
  order: number,
  icon: SettingsSectionDef["icon"],
  component: ComponentType,
  labelKey = `settings.${key}`,
) {
  settingsRegistry.register({
    id: key,
    key,
    label: () => i18n.t(labelKey),
    icon,
    group,
    order,
    component,
  });
}

registerPage("general", "system", 0, Settings, GeneralSection);
registerSettingsSearchEntries(builtinSearchEntries);
registerPage("proxy", "system", 5, Globe, ProxySection);
registerPage("workspaces", "workspace", 0, FolderSymlink, WorkspacesSection);
registerPage("archivedSessions", "workspace", 1, Archive, ArchivedSessionsSection);
registerPage("agents", "system", 3, Bot, BotsPane);
registerPage("prompts", "system", 4, FileText, PromptsPane);
registerPage("webAccess", "system", 1, Smartphone, WebAccessSection);
registerPage("shortcuts", "system", 2, Keyboard, ShortcutsSection, "shortcuts.sectionTitle");

/**
 * Capability pages (Skills / MCP) load lazily: opening ordinary settings must
 * not scan skill directories, touch the network or read MCP config files.
 * The fallback is a quiet line — the settings shell already shows the title.
 */
function lazySection(
  loader: () => Promise<{ default: ComponentType }>,
): ComponentType {
  const Lazy = lazy(loader);
  return function LazySettingsSection() {
    const { t } = useTranslation();
    return (
      <Suspense
        fallback={
          <p className="py-8 text-body-2-regular text-text-tertiary">
            {t("common.loading")}
          </p>
        }
      >
        <Lazy />
      </Suspense>
    );
  };
}

const LazySkillsSection = lazySection(() =>
  import("@/features/skills/SkillsSection").then((module) => ({
    default: module.SkillsSection,
  })),
);
const LazyMcpSection = lazySection(() =>
  import("@/features/mcp/McpSection").then((module) => ({
    default: module.McpSection,
  })),
);
// 电脑操控入口：暂时隐藏，恢复时取消注释。
// const LazyComputerUseSection = lazySection(() =>
//   import("./ComputerUseSection").then((module) => ({
//     default: module.ComputerUseSection,
//   })),
// );

registerPage("skills", "capabilities", 0, Sparkles, LazySkillsSection);
registerPage("mcp", "capabilities", 1, Plug, LazyMcpSection);
registerPage("mcpServer", "capabilities", 3, Cable, McpServerSection);
// 电脑操控入口：暂时隐藏，恢复时取消注释。
// registerPage("computerUse", "capabilities", 2, MousePointer2, LazyComputerUseSection);

// 宿主翻译设置在插件注册的设置页（order 从 0 起）之前。
registerPage(TRANSLATION_SETTINGS_PAGE, "plugins", -1, Languages, PluginTranslationSection);
registerPage("pet", "misc", 4, PawPrint, PetSection);
registerPage("update", "misc", 1, RefreshCw, UpdateSection, "settings.checkUpdates");
registerPage("about", "misc", 2, Info, AboutSection);
registerPage("diagnostics", "misc", 3, Activity, PerformanceDiagnosticsSection, "diagnostics.title");
registerPage("betaFeatures", "misc", 0, FlaskConical, BetaFeaturesSection);

ENGINE_IDS.forEach((engine, index) => {
  settingsRegistry.register({
    id: `cli:${engine}`,
    key: `cli:${engine}`,
    label: () => CLI_DISPLAY_NAMES[engine],
    icon: engineNavIcon(engine),
    group: "cli",
    order: index,
    component: () => <CliConfigSection engine={engine} />,
  });
});

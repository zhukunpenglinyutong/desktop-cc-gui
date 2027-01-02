import { IS_WINDOWS, isWeb } from "@/lib/platform";
import { shortcutActions } from "@/features/shortcuts/actions";
import { BETA_FEATURES } from "./beta-features";
import { ENGINE_IDS, type EngineId } from "./providers";
import { cliCardLayout, notificationAnchor, visibleNotifications } from "./settings-catalog";
import type { SettingsSearchCoordinates, SettingsSearchEntry } from "./settings-search";

/**
 * Index only the fixed controls of each page. The page title covers pages
 * made entirely of user data (archives, usage charts, prompts). Never mount a
 * page to discover its rows: doing so can trigger real IPC or plugin code.
 * builtin-search.test.tsx checks the rendered anchors in both directions.
 */
type RowOptions = Pick<SettingsSearchCoordinates, "keywords" | "activatorAnchor"> & {
  labelKey?: string;
};

function pageRows(page: string, sectionKey?: string) {
  return (anchor: string, options: RowOptions = {}): SettingsSearchEntry => ({
    page,
    anchor,
    labelKey: `settings.${anchor}`,
    ...(sectionKey && { sectionKey }),
    ...options,
  });
}

const appearance = pageRows("general", "settings.appearance");
const behavior = pageRows("general", "settings.behavior");
const pet = pageRows("pet");
const proxy = pageRows("proxy", "settings.proxy");
const web = pageRows("webAccess");
const workspace = pageRows("workspaces");
const translation = pageRows("pluginTranslation", "settings.pluginTranslation");

function cliPageEntries(engine: EngineId): SettingsSearchEntry[] {
  const row = pageRows(`cli:${engine}`);
  const layout = cliCardLayout(engine);
  const rows: SettingsSearchEntry[] = [];
  if (layout.official) rows.push(row("cliOfficial"));
  if (layout.bin) rows.push(row("cliBinPath", { labelKey: "settings.cliCustomPath" }));
  if (layout.home) rows.push(row("cliHomePath", { labelKey: "settings.cliCustomHome" }));
  rows.push(row("cliCustomModels"));
  if (layout.workspaceExtensions) rows.push(row("cliWorkspaceExtensions"));
  if (engine === "dsh") {
    rows.push(row("dshHost", { labelKey: "settings.dshLocalHost" }));
    rows.push(row("dshConnection", { labelKey: "settings.dshConnectionSettings" }));
    for (const anchor of ["dshCustomPath", "dshHostAddress", "dshAutoStart"]) {
      rows.push(row(anchor, { activatorAnchor: "dshConnection" }));
    }
  }
  if (engine === "pi" || engine === "omp") {
    for (const anchor of ["piAuthOauth", "piAuthApiKey", "piAuthCustom"]) {
      rows.push(row(anchor, { labelKey: `settings.${anchor}Title` }));
    }
  }
  if (engine === "codebuddy") {
    rows.push(row("codebuddyAuth", { labelKey: "settings.codebuddyAccountTitle" }));
  }
  rows.push(row("cliChannels"));
  return rows;
}

// Keep page and row order stable. Controls inside an initially closed card
// carry its activator, so the shell opens the card before locating the row.
export const builtinSearchEntries: SettingsSearchEntry[] = [
  appearance("theme"),
  ...(IS_WINDOWS ? [appearance("titlebar")] : []),
  appearance("language"),
  appearance("uiZoom"),
  appearance("typographyAdvanced"),
  ...["uiFontSize", "contentFontSize", "codeFontSize", "uiFontWeight"].map(
    (field) => appearance(field, { activatorAnchor: "typographyAdvanced" }),
  ),
  appearance("chatWideLayout", {
    keywords: ["wide", "width", "layout", "full width", "宽度", "全宽", "留白"],
  }),
  appearance("chatColumnWidth", {
    keywords: ["column", "width", "reading", "留白", "宽度", "行宽", "750", "960", "1200"],
  }),
  appearance("fontFamily"),
  appearance("codeFontFamily"),
  appearance("sidebarThreadLimit"),

  behavior("sendShortcut"),
  behavior("thinkingAutoCollapse"),
  behavior("thinkingDefaultCollapsed"),
  behavior("alwaysShowReplyDetails", {
    keywords: [
      "reply details", "meta", "metadata", "token", "usage", "duration", "model",
      "effort", "回复明细", "元信息", "耗时", "用量", "模型", "推理档位",
    ],
  }),
  behavior("promptSuggestions"),
  behavior("promptHistory"),
  behavior("fileTreeHideIgnored", {
    keywords: ["gitignore", ".gitignore", "ignored", "hidden", "file tree", "忽略", "隐藏", "文件树"],
  }),
  {
    page: "general",
    anchor: "promptHistoryManage",
    labelKey: "settings.promptHistoryManageTitle",
    sectionKey: "settings.promptHistoryManage",
  },
  ...visibleNotifications.map(({ field, keywords }) =>
    behavior(notificationAnchor(field), { labelKey: `settings.${field}`, keywords }),
  ),

  pet("petEnabled", { keywords: ["pet", "spritesheet"] }),
  pet("petCharacter", { keywords: ["pet"] }),
  pet("petScale", { keywords: ["pet"] }),
  proxy("proxyEnabled"),
  proxy("proxyAddress"),

  ...shortcutActions.map(({ id, labelKey, category }) => ({
    page: "shortcuts", anchor: id, labelKey, sectionKey: `shortcuts.groups.${category}`,
  })),
  { page: "update", anchor: "appVersion", labelText: "CC GUI" },
  {
    page: "update",
    anchor: "checkUpdates",
    labelKey: "settings.checkUpdates",
    keywords: ["update", "version"],
  },
  ...BETA_FEATURES.map(({ id, labelKey }) => ({ page: "betaFeatures", anchor: id, labelKey })),

  web("webLanTab", { labelKey: "settings.webLan" }),
  web("webWanTab", { labelKey: "settings.webWan" }),
  ...["webAuth", "webDevices", "webRelay", "webRelayDeploy"].map(
    (anchor) => web(anchor, { activatorAnchor: "webWanTab" }),
  ),

  ...ENGINE_IDS.flatMap(cliPageEntries),

  ...["custom", "builtIn"].map((tab) => ({
    page: "agents", anchor: tab, activatorAnchor: tab,
    labelKey: tab === "custom" ? "settings.agentTabCustom" : "settings.agentTabBuiltIn",
  })),
  ...["installed", "discover", "usage"].map((tab) => ({
    page: "skills", anchor: tab, activatorAnchor: tab, labelKey: `skills.tabs.${tab}`,
  })),

  workspace("workspaceGroups"),
  workspace("projects"),
  // The web bridge does not route grant_root or render its card.
  ...(isWeb ? [] : [workspace("grantedRoots")]),

  translation("translationEngine", { keywords: ["translate", "translation", "翻译", "перевод"] }),
  translation("translationModel", { keywords: ["translate", "translation", "翻译", "model"] }),
  {
    page: "diagnostics",
    anchor: "renderScan",
    labelKey: "diagnostics.renderPanelTitle",
    keywords: ["react-scan"],
  },
];

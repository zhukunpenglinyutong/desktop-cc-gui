import i18n from "i18next";

/** 后端错误前缀对应的文案保留原始错误详情，区分失败阶段。 */
const ERROR_PREFIXES_WITH_DETAIL: [prefix: string, key: string][] = [
  ["GIT_UNSAFE_REPO:", "git.unsafeRepo"],
  ["GIT_OPEN_FAILED:", "git.openFailed"],
  ["CCGUI_CODEX_RENAME_FAILED:", "chat.codexRenameFailed"],
  ["CCGUI_CODEX_TITLE_INDEX_FAILED:", "chat.codexTitleIndexFailed"],
];

function errorWithDetail(text: string): string | null {
  for (const [prefix, key] of ERROR_PREFIXES_WITH_DETAIL) {
    if (!text.startsWith(prefix)) continue;
    const detail = text.slice(prefix.length).trim();
    const localized = i18n.t(key, { message: detail });
    return localized && localized !== key ? localized : null;
  }
  return null;
}

/**
 * Normalize an unknown thrown value to displayable text. Tauri command
 * errors arrive as plain strings or serialized objects, so Error.message
 * alone is not enough; unstringifiable values degrade to String().
 */
export function errorText(err: unknown): string {
  const text = typeof err === "string" ? err : err instanceof Error ? err.message : null;
  if (text !== null) {
    if (text === "CCGUI_SESSION_DELETE_REFUSED") {
      return i18n.t("chat.sessionDeleteRefused") || text;
    }
    if (text === "CCGUI_CODEX_HISTORY_RECOVERY_FAILED") {
      return i18n.t("chat.codexHistoryRecoveryFailed") || text;
    }
    if (text === "CCGUI_SESSION_NOT_FOUND") {
      return i18n.t("chat.renameSessionMissing") || text;
    }
    if (text.startsWith("CCGUI_SESSION_NATIVE_BUSY:")) {
      return i18n.t("chat.nativeSessionBusy") || text;
    }
    if (text.startsWith("CCGUI_SESSION_NATIVE_UPDATE_FAILED:")) {
      return `${i18n.t("chat.nativeSessionUpdateFailed")} (${text.slice("CCGUI_SESSION_NATIVE_UPDATE_FAILED:".length).trim()})`;
    }
    if (text.startsWith("CCGUI_SESSION_TITLE_INDEX_FAILED:")) {
      return `${i18n.t("chat.nativeTitleIndexFailed")} (${text.slice("CCGUI_SESSION_TITLE_INDEX_FAILED:".length).trim()})`;
    }
    const localized = errorWithDetail(text);
    if (localized !== null) return localized;
    const missingProvider = "CCGUI_PROVIDER_NOT_FOUND:";
    if (text.startsWith(missingProvider)) {
      return i18n.t("chat.channelMissing", { id: text.slice(missingProvider.length).trim() }) || text;
    }
    const prefix = "CCGUI_PROVIDER_MIGRATION_CONFLICT:";
    if (text.startsWith(prefix)) {
      try {
        const detail = JSON.parse(text.slice(prefix.length));
        if (typeof detail.path === "string" && typeof detail.backup === "string") {
          return i18n.t("settings.cliMigrationConflict", { path: detail.path, backup: detail.backup }) || text;
        }
      } catch { /* Preserve malformed/unknown backend errors verbatim. */ }
    }
    if (text === "Invalid Codex channel config.toml") {
      return i18n.t("settings.cliCodexConfigInvalid") || text;
    }
    return text;
  }
  try {
    return JSON.stringify(err);
  } catch {
    return String(err);
  }
}

import i18n from "i18next";
import type { CodexForkChannel } from "./ipc";

/** Only a structured conflict from the Codex adapter can offer a branch.
 *  Plain text and missing-provider errors have no verified destination. */
export function codexProviderError(text: string): { message: string; channel?: CodexForkChannel } | null {
  if (text === "CCGUI_CODEX_PROVIDER_SELECTION_REQUIRED") {
    return { message: i18n.t("chat.codexProviderSelectionRequired") };
  }
  if (text === "Invalid Codex channel config.toml") {
    return { message: i18n.t("settings.cliConfigTomlError") };
  }
  if (text === "CCGUI_CODEX_PROVIDER_CHECK_FAILED") {
    return { message: i18n.t("chat.codexProviderCheckFailed") };
  }
  const missing = "CCGUI_CODEX_PROVIDER_MISSING:";
  if (text.startsWith(missing)) {
    const requiredProvider = text.slice(missing.length).trim();
    return requiredProvider ? { message: i18n.t("chat.codexProviderMissing", { requiredProvider }) } : null;
  }
  const prefix = "CCGUI_CODEX_PROVIDER_CONFLICT:";
  if (!text.startsWith(prefix)) return null;
  try {
    const { requiredProvider, modelProvider, providerId } = JSON.parse(text.slice(prefix.length));
    if (![requiredProvider, modelProvider, providerId].every(id => typeof id === "string" && id.trim()) ||
        requiredProvider === modelProvider) return null;
    return {
      message: i18n.t("chat.codexProviderConflict", { requiredProvider, modelProvider }),
      channel: { modelProvider, providerId },
    };
  } catch {
    return null;
  }
}

/** 后端错误前缀对应的文案保留原始错误详情，区分失败阶段。 */
const ERROR_PREFIXES_WITH_DETAIL: [prefix: string, key: string][] = [
  ["GIT_UNSAFE_REPO:", "git.unsafeRepo"],
  ["GIT_OPEN_FAILED:", "git.openFailed"],
  ["GIT_COMMIT_INDEX_FAILED:", "git.commitIndexFailed"],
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
    if (text === "GIT_COMMIT_CHANGED") return i18n.t("git.commitChanged") || text;
    if (text === "GIT_DISCARD_UNSAFE") return i18n.t("git.discardUnsafe") || text;
    if (text === "GIT_WRITE_BUSY") return i18n.t("git.writeBusy") || text;
    if (text === "GIT_STATUS_TIMEOUT") return i18n.t("git.statusTimeout") || text;
    if (text === "CCGUI_SESSION_DELETE_REFUSED") {
      return i18n.t("chat.sessionDeleteRefused") || text;
    }
    if (text === "CCGUI_CODEX_HISTORY_RECOVERY_FAILED") {
      return i18n.t("chat.codexHistoryRecoveryFailed") || text;
    }
    if (text === "CCGUI_CODEX_CHANNEL_CHANGED") {
      return i18n.t("chat.codexChannelChanged") || text;
    }
    if (text === "CCGUI_CODEX_FORK_SOURCE_CHANGED") {
      return i18n.t("chat.codexForkSourceChanged") || text;
    }
    const provider = codexProviderError(text);
    if (provider) return provider.message;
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

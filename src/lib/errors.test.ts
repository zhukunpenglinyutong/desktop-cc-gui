import { expect, it } from "vitest";
import i18n from "./i18n";
import { errorText } from "./errors";

it("localizes provider migration conflicts from native and web errors", async () => {
  const path = "D:\\配置\\config.toml";
  const backup = "D:\\备份\\config.toml";
  const message = "CCGUI_PROVIDER_MIGRATION_CONFLICT:" + JSON.stringify({ path, backup });
  await i18n.changeLanguage("zh");
  expect(errorText(message)).toContain("旧版渠道配置无法自动恢复");
  expect(errorText(message)).toContain(path);
  await i18n.changeLanguage("en");
  expect(errorText(new Error(message))).toContain("Both files have been preserved");
  expect(errorText(new Error(message))).toContain(backup);
});

it("localizes a refused edit of a compressed transcript", async () => {
  await i18n.changeLanguage("zh");
  expect(errorText("CCGUI_SESSION_EDIT_COMPRESSED")).toContain("暂不支持编辑");
  await i18n.changeLanguage("en");
  expect(errorText(new Error("CCGUI_SESSION_EDIT_COMPRESSED"))).toContain(
    "cannot be edited",
  );
});

it("preserves unknown and malformed errors", () => {
  expect(errorText("CCGUI_PROVIDER_MIGRATION_CONFLICT:invalid")).toBe("CCGUI_PROVIDER_MIGRATION_CONFLICT:invalid");
  expect(errorText(new Error("disk full"))).toBe("disk full");
});

it("distinguishes git ownership failures from a missing repository", async () => {
  await i18n.changeLanguage("zh");
  const unsafe = errorText("GIT_UNSAFE_REPO:repository path 'C:/x' is not owned by current user");
  expect(unsafe).toContain("所有权不受信任");
  expect(unsafe).toContain("safe.directory");
  expect(unsafe).toContain("C:/x");
  const open = errorText("GIT_OPEN_FAILED:path too long");
  expect(open).toContain("无法打开 Git 仓库");
  expect(open).toContain("path too long");
  await i18n.changeLanguage("en");
  expect(errorText("GIT_UNSAFE_REPO:x")).toContain("safe.directory");
  expect(errorText("GIT_OPEN_FAILED:x")).toContain("Could not open the git repository");
});

it("localizes a rename that did not update any session", async () => {
  await i18n.changeLanguage("zh");
  expect(errorText("CCGUI_SESSION_NOT_FOUND")).toContain("未能保存名称");
  await i18n.changeLanguage("en");
  expect(errorText(new Error("CCGUI_SESSION_NOT_FOUND"))).toContain("The name was not saved");
});

it("explains native session contention and a committed title with a failed index", async () => {
  await i18n.changeLanguage("zh");
  expect(errorText("CCGUI_SESSION_NATIVE_BUSY: running")).toContain("停止正在运行的 Claude 会话");
  expect(errorText("CCGUI_SESSION_NATIVE_UPDATE_FAILED: permission denied")).toContain("原生会话操作失败");
  expect(errorText("CCGUI_SESSION_NATIVE_UPDATE_FAILED: permission denied")).toContain("permission denied");
  const partial = errorText("CCGUI_SESSION_TITLE_INDEX_FAILED: database locked");
  expect(partial).toContain("原生标题已保存");
  expect(partial).toContain("database locked");
  await i18n.changeLanguage("en");
  expect(errorText(new Error("CCGUI_SESSION_NATIVE_BUSY: running"))).toContain("before renaming or deleting");
});

it("explains a refused session deletion without claiming success", async () => {
  const refused = "CCGUI_SESSION_DELETE_REFUSED";
  await i18n.changeLanguage("zh");
  expect(errorText(refused)).toContain("会话和备份均已保留");
  await i18n.changeLanguage("ko");
  expect(errorText(refused)).toContain("삭제를 취소");
  await i18n.changeLanguage("en");
  expect(errorText(new Error(refused))).toContain("backups were kept");
});

it.each([
  ["zh", "无法确认 Codex 是否已保存新名称", "Codex 已保存新名称"],
  ["en", "Could not confirm whether Codex saved the new name", "Codex saved the new name"],
  ["ko", "Codex에 새 이름이 저장되었는지 확인할 수 없습니다", "Codex에 새 이름을 저장했지만"],
])("distinguishes unconfirmed Codex renames from local index failures in %s", async (language, unknown, saved) => {
  await i18n.changeLanguage(language);
  const uncertain = errorText("CCGUI_CODEX_RENAME_FAILED: timed out");
  expect(uncertain).toContain(unknown);
  expect(uncertain).toContain("Codex CLI");
  expect(uncertain).toContain("timed out");
  const partial = errorText(new Error("CCGUI_CODEX_TITLE_INDEX_FAILED: database locked"));
  expect(partial).toContain(saved);
  expect(partial).toContain("database locked");
});

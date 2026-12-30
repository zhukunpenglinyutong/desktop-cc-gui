import type { AppSettings } from "@/lib/ipc";
import { IS_WINDOWS, isWeb } from "@/lib/platform";
import type { EngineId } from "./providers";

// Share platform visibility with search. The master switch hides its children
// while off, but searching for an event still takes the user to this page.
const notificationRows = [
  { field: "notificationsEnabled", keywords: ["系统通知", "通知提醒", "消息提醒", "notification", "notify"] },
  { field: "notificationSoundEnabled", keywords: ["通知提示音", "通知声音", "notification sound"] },
  { field: "notifyOnCompletion", keywords: ["对话完成提醒", "完成通知", "completion notification"] },
  { field: "notifyOnQuestion", keywords: ["提问提醒", "交互提醒", "审批提醒", "question notification"] },
  { field: "notifyOnInterrupted", keywords: ["中断提醒", "API中断提醒", "连接断开提醒", "interrupted notification"] },
  { field: "notifyOnError", keywords: ["异常提醒", "错误提醒", "失败提醒", "error notification"] },
  { field: "notifyWhenUnfocusedOnly", keywords: ["后台提醒", "仅未激活提醒", "unfocused"] },
] as const;

export const visibleNotifications = notificationRows.filter(
  ({ field }) => field !== "notificationSoundEnabled" || (IS_WINDOWS && !isWeb),
);

export function notificationAnchor(field: typeof notificationRows[number]["field"]) {
  return field === "notificationsEnabled" ? "notifications" : field;
}

// DSH owns its executable picker in the collapsed host connection card.
const binFields = {
  claude: "claudeBin",
  kimi: "kimiBin",
  grok: "grokBin",
  codex: "codexBin",
  pi: "piBin",
  omp: "ompBin",
  agy: "agyBin",
  opencode: "opencodeBin",
  qoder: "qoderBin",
  "qoder-cn": "qoderCnBin",
  minimax: "minimaxBin",
  codebuddy: "codebuddyBin",
} as const satisfies Record<Exclude<EngineId, "dsh">, keyof AppSettings>;

export function cliCardLayout(engine: EngineId) {
  return {
    official: engine !== "dsh",
    bin: engine === "dsh" || (engine === "codex" && isWeb) ? null : binFields[engine],
    home: engine === "codex",
    workspaceExtensions: engine === "omp" && !isWeb,
  };
}

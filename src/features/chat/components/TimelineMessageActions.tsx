import { useTranslation } from "react-i18next";
import Copy from "lucide-react/dist/esm/icons/copy";
import Check from "lucide-react/dist/esm/icons/check";
import GitFork from "lucide-react/dist/esm/icons/git-fork";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import Undo2 from "lucide-react/dist/esm/icons/undo-2";
import { useCopied } from "@/hooks/use-copied";
import { sha256Hex } from "@/lib/sha256";
import { cx } from "@/utils/cx";
import { engineSupportsFork, revertUnavailableReason, type ForkUnavailable } from "../fork";
import { useChatStore } from "../store";
import type { ForkAnchorTarget } from "./turn-anchors";

const ICON_BTN =
  "message-action-btn flex size-6 cursor-pointer items-center justify-center rounded-md text-foreground-icon-secondary transition-colors hover:bg-background-tertiary-hover hover:text-foreground-icon-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring focus-visible:outline-none aria-disabled:cursor-not-allowed aria-disabled:opacity-50 aria-disabled:hover:bg-transparent aria-disabled:hover:text-foreground-icon-secondary";

/** 两种禁用分开表达（ui-ux-spec §3「两种禁用分开」）：等待态说"正在做"，
 *  光标是 `wait`；其余（流式期间"还轮不到你"）用 `not-allowed` + 更低的强调。
 *  分两个常量而不是叠加 class，是因为同族的 cursor 工具类会互相覆盖。 */
const ICON_BTN_BUSY = "disabled:cursor-wait disabled:opacity-70";
const ICON_BTN_FROZEN =
  "disabled:cursor-not-allowed disabled:opacity-50 disabled:hover:bg-transparent disabled:hover:text-foreground-icon-secondary";

/** 复制按钮（两侧共用）。
 *
 *  `disabled` 只用于**流式期间**：回复还在增长时点复制只能拿到半句话，而复制成功
 *  会立刻把按钮切成「已复制」——用户以为复制到了完整内容（ui-ux-spec §3「流式期间
 *  保留占位 + 禁用」）。这类原因自明，用原生 `disabled` 即可，不加 tooltip。 */
function CopyButton({
  text,
  className = "",
  disabled = false,
}: {
  text: string;
  className?: string;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();
  return (
    <button
      type="button"
      // ui-ux-spec §4.2：复制没有别的成功信号，可访问名一起改成「已复制」。
      aria-label={copied ? t("chat.copied") : t("chat.copy")}
      title={copied ? t("chat.copied") : t("chat.copy")}
      disabled={disabled}
      onClick={() => copy(text)}
      className={`${ICON_BTN} ${ICON_BTN_FROZEN} message-copy-btn ${className}`}
    >
      {copied ? (
        <Check className="size-3.5 text-lime-500" aria-hidden />
      ) : (
        <Copy className="size-3.5" aria-hidden />
      )}
    </button>
  );
}

/** 创建分支按钮（**只出现在助手回复下方**；用户气泡没有入口，见 `UserCopyActions`）。可见性由调用方给（「这条消息能否当分叉锚点」），
 *  不可用时**保留占位**：流式期间禁用而非隐藏，看得见但明确不可用比凭空消失
 *  更诚实，也避免回复结束时多出一行的布局跳动（ui-ux-spec §3）。
 *
 *  禁用分两种，不能混（ui-ux-spec §3「两种禁用分开」）：
 *  - **前提不满足**（远程会话 / 引擎不支持）：原因不写在按钮形状上，用户猜不
 *    出来，所以给 `title` 说明缺什么；原生 `disabled` 收不到 hover / focus，
 *    解释文案等于没写，故这类走 `aria-disabled` + 点击守卫。
 *  - **进行中**（这次分叉还在飞，防双击重复分叉）：`disabled:cursor-wait`——
 *    等待态不能用来表达"你还没准备好前提"。
 *  流式期间属于前者之外的第三种：原因自明，原生 `disabled` 即可。 */
function ForkButton({
  unavailable,
  onFork,
  className = "",
}: {
  unavailable: ForkUnavailable | null;
  onFork: () => void;
  className?: string;
}) {
  const { t } = useTranslation();
  const blockedReason =
    unavailable === "remote"
      ? t("chat.forkUnavailableRemote")
      : unavailable === "engine"
        ? t("chat.forkUnavailableEngine")
        : unavailable === "image-only"
          ? t("chat.forkUnavailableImageOnly")
          : null;
  return (
    <button
      type="button"
      // 图标刻意不用 GitBranch：状态栏的 git 分支切换器已经占用那个形状，
      // 两者在同一个应用里不该长得一样（design §4.3.1）。
      aria-label={t("chat.forkConversation")}
      title={blockedReason ?? t("chat.forkConversation")}
      aria-disabled={blockedReason ? true : undefined}
      disabled={unavailable !== null && !blockedReason}
      onClick={() => {
        if (unavailable !== null) return;
        onFork();
      }}
      className={cx(
        ICON_BTN,
        "message-fork-btn",
        unavailable === "busy" ? ICON_BTN_BUSY : ICON_BTN_FROZEN,
        className,
      )}
    >
      <GitFork className="size-3.5" aria-hidden />
    </button>
  );
}

/** Assistant message actions: 复制常驻（高频、成功反馈靠图标），分叉只在
 *  悬停 / 聚焦时显形（低频、图标本身没有成功反馈，常驻只会给长对话加噪声）。 */
export function MessageActions({
  text,
  live,
  showFork,
  forkUnavailable,
  onFork,
}: {
  text: string;
  /** 本轮还在流式：复制与分叉**一起**禁用（规范要求两个按钮同源），避免复制到半句话。 */
  live: boolean;
  /** 这一行是回合末尾且能回溯到该轮用户消息；不能时只撤掉分支按钮，复制仍在。 */
  showFork: boolean;
  forkUnavailable: ForkUnavailable | null;
  onFork: () => void;
}) {
  return (
    <div className="flex items-center gap-0.5">
      <CopyButton text={text} disabled={live} />
      {showFork && (
        <ForkButton
          unavailable={forkUnavailable}
          onFork={onFork}
          // 分叉不常驻：悬停这条回复（或键盘 Tab 到它）才显形，与用户气泡的
          // 复制入口同一形态。视觉噪声归零，占位尺寸不变，显隐不引起布局跳动。
          className="opacity-0 transition-opacity duration-150 group-hover:opacity-100 focus-visible:opacity-100 motion-reduce:transition-none"
        />
      )}
    </div>
  );
}

export function RevertNotice() {
  const { t } = useTranslation();
  return (
    <p role="status" className="py-1 text-center text-caption-1-regular text-text-tertiary">
      {t("chat.revertContextNotice")}
    </p>
  );
}

export function UserActions({
  text,
  images,
  ownTurnAnchor,
  previousTurnAnchor,
  engine,
  sessionId,
  workspacePath,
  sessionRemote,
  forkPending,
  messageLive,
}: {
  text: string;
  images: string[];
  ownTurnAnchor: ForkAnchorTarget | null;
  previousTurnAnchor: ForkAnchorTarget | null;
  engine: string;
  sessionId: string | null;
  workspacePath: string;
  sessionRemote: boolean;
  forkPending: boolean;
  messageLive: boolean;
}) {
  const { t } = useTranslation();
  const requestRevert = useChatStore((s) => s.requestRevert);
  if (!ownTurnAnchor) {
    return text.trim() ? (
      <div className="mt-0.5 flex items-center gap-0.5">
        <CopyButton
          text={text}
          className="opacity-0 transition-opacity duration-150 group-hover:opacity-100 focus-visible:opacity-100"
        />
      </div>
    ) : null;
  }
  const unavailable = revertUnavailableReason({
    sessionId,
    remote: sessionRemote,
    live: messageLive,
    pending: forkPending,
  });
  const reason = {
    remote: "chat.revertUnavailableRemote",
    unsaved: "chat.revertUnsaved",
    busy: "chat.revertWorking",
    live: "chat.revertRunning",
  } as const;
  const blockedReason = unavailable ? t(reason[unavailable]) : null;
  const disabled = unavailable === "busy" || unavailable === "live";
  const request = (mode: "edit" | "revert") => {
    if (unavailable !== null || !sessionId) return;
    void requestRevert({
      engine,
      sessionId,
      workspacePath,
      mode,
      text,
      images,
      turnAnchor: {
        userTextSha256: sha256Hex(ownTurnAnchor.text),
        seqHint: ownTurnAnchor.seq,
        tailOccurrence: ownTurnAnchor.tail,
        ...(ownTurnAnchor.liveTurnId ? { liveTurnId: ownTurnAnchor.liveTurnId } : {}),
        ...(ownTurnAnchor.transcriptTimestamp ? { transcriptTimestamp: ownTurnAnchor.transcriptTimestamp } : {}),
      },
      forkAnchor: engineSupportsFork(engine) && previousTurnAnchor?.text.trim() ? {
        userTextSha256: sha256Hex(previousTurnAnchor.text),
        seqHint: previousTurnAnchor.seq,
        tailOccurrence: previousTurnAnchor.tail,
      } : null,
    });
  };
  const btnClass = cx(
    ICON_BTN,
    "message-revert-btn",
    unavailable === "busy" ? ICON_BTN_BUSY : ICON_BTN_FROZEN,
    "opacity-0 transition-opacity duration-150 group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:opacity-100",
  );
  return (
    <div className="mt-0.5 flex items-center gap-0.5">
      <button
        type="button"
        aria-label={t("chat.editMessage")}
        title={blockedReason ?? t("chat.editMessage")}
        aria-disabled={blockedReason ? true : undefined}
        disabled={disabled}
        onClick={() => request("edit")}
        className={btnClass}
      >
        <Pencil className="size-3.5" aria-hidden />
      </button>
      {text.trim() && (
        <CopyButton
          text={text}
          className="opacity-0 transition-opacity duration-150 group-hover:opacity-100 focus-visible:opacity-100"
        />
      )}
      <button
        type="button"
        aria-label={t("chat.revertMessage")}
        title={blockedReason ?? t("chat.revertMessage")}
        aria-disabled={blockedReason ? true : undefined}
        disabled={disabled}
        onClick={() => request("revert")}
        className={btnClass}
      >
        <Undo2 className="size-3.5" aria-hidden />
      </button>
    </div>
  );
}

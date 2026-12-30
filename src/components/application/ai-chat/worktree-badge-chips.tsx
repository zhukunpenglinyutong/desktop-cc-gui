"use client";

import type { WorktreeBadgeTone } from "@ccgui/plugin-sdk";
import { useTranslation } from "react-i18next";
import Check from "lucide-react/dist/esm/icons/check";
import Eye from "lucide-react/dist/esm/icons/eye";
import FolderX from "lucide-react/dist/esm/icons/folder-x";
import GitBranch from "lucide-react/dist/esm/icons/git-branch";
import GitCommitHorizontal from "lucide-react/dist/esm/icons/git-commit-horizontal";
import GitMerge from "lucide-react/dist/esm/icons/git-merge";
import GitPullRequestClosed from "lucide-react/dist/esm/icons/git-pull-request-closed";
import Link2Off from "lucide-react/dist/esm/icons/link-2-off";
import Tag from "lucide-react/dist/esm/icons/tag";
import Wrench from "lucide-react/dist/esm/icons/wrench";
import { PinnableTooltipButton } from "@/components/base/tooltip/tooltip";
import type { ResolvedWorktreeBadge } from "@/features/plugins/runtime/worktree-badges";
import { cx } from "@/utils/cx";

const TONE_CLASS: Record<WorktreeBadgeTone, string> = {
  neutral: "bg-background-tertiary-default text-text-secondary",
  blue: "bg-status-blue-background text-status-blue-text",
  cyan: "bg-status-cyan-background text-status-cyan-text",
  green: "bg-status-green-background text-status-green-text",
  lime: "bg-status-lime-background text-status-lime-text",
  yellow: "bg-status-yellow-background text-status-yellow-text",
  rose: "bg-status-rose-background text-status-rose-text",
  purple: "bg-status-purple-background text-status-purple-text",
};

// The Worktrees container measures the available row width, excluding the
// sidebar's 12px padding on each side. 226 / 256 / 290 correspond to 250 / 280 / 314.
const CHIP_CLASS = "inline-flex min-w-[17px] items-center justify-center gap-1 rounded-sm px-1 py-px text-caption-2-medium";
const ICON_CLASS = "size-3 shrink-0";

/** The SDK supplies text, not icon names. Match known status captions (with
 *  optional compact ages), never infer a plugin's meaning from its color. */
function badgeIcon(status: string) {
  switch (status) {
    case "待修复": case "Chg": return Wrench;
    case "待复审": case "Re":
    case "待审查": case "New":
    case "审查中": case "Rev":
    case "人工审核": case "Sign": return Eye;
    case "已通过": case "OK":
    case "已完成": case "Done": return Check;
    case "已合并": case "Merge": return GitMerge;
    case "已关闭": case "Closed": return GitPullRequestClosed;
    default: return Tag;
  }
}

/** Restore the prefix before the age. 审查中 needs a distinct short form from 待审查. */
function TaskCaption({ status, age }: { status: string; age: string }) {
  const { t } = useTranslation();
  const caption = status === "审查中" ? (
    <>
      <span className="@min-[256px]:hidden">{t("worktree.reviewingShort")}</span>
      <span className="@max-[256px]:hidden">{status}</span>
    </>
  ) : (
    <><span className="@max-[256px]:hidden">{status[0]}</span>{status.slice(1)}</>
  );
  return <>{caption}{age && <span className="@max-[290px]:hidden">{age}</span>}</>;
}

export function WorktreeBadgeChips({ badges }: { badges: readonly ResolvedWorktreeBadge[] }) {
  return badges.map((badge) => {
    const { label, tooltip } = badge;
    const status = label.replace(/·?\d+[mhd]$/, "");
    const Icon = badgeIcon(status);
    // Only shorten recognized captions. A custom plugin label may also start with 待 or 已.
    const compact = Icon !== Tag && (/^[待已]..$/.test(status) || status === "审查中");
    const content = (
      <>
        <Icon aria-hidden className={cx(ICON_CLASS, compact && "@min-[226px]:@max-[290px]:hidden")} />
        <span className={cx(
          "truncate",
          compact ? "@max-[226px]:hidden" : "@max-[290px]:hidden",
          badge.tone === "green" && "text-status-green-label",
        )}>
          {compact ? <TaskCaption status={status} age={label.slice(status.length)} /> : label}
        </span>
      </>
    );
    const title = compact && tooltip && !tooltip.includes(status) ? `${label}\n${tooltip}` : tooltip || label;
    const classes = cx(
      CHIP_CLASS, TONE_CLASS[badge.tone], "@max-[212px]:size-[17px]",
      compact ? "@max-[226px]:size-[19px]" : "@max-[290px]:size-[19px]",
      compact && badges.length > 1 && "@min-[226px]:@max-[290px]:px-0.5",
    );
    return badge.onClick ? (
      <button
        key={badge.key}
        type="button"
        aria-label={label}
        title={title}
        onClick={(event) => {
          event.stopPropagation();
          badge.onClick?.();
        }}
        className={cx(classes, "cursor-pointer outline-none transition-opacity duration-150 ease hover:opacity-80 focus-visible:ring-2 focus-visible:ring-border-focus-ring")}
      >
        {content}
      </button>
    ) : (
      <span key={badge.key} role="img" aria-label={label} title={title} className={classes}>{content}</span>
    );
  });
}

const GIT_ICONS = {
  detached: GitCommitHorizontal,
  unlisted: Link2Off,
  missingDirectory: FolderX,
};

const DETAILS_CLASS = "cursor-help outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring";

/** External rows are already Add buttons, so leave the status static there. */
export function WorktreeGitBadge({ status, details }: {
  status?: keyof typeof GIT_ICONS;
  details?: string;
}) {
  const { t } = useTranslation();
  const Icon = status ? GIT_ICONS[status] : GitBranch;
  const label = status ? t(`worktree.${status}`) : t("git.branch");
  const classes = status
    ? cx(CHIP_CLASS, status === "missingDirectory" ? TONE_CLASS.rose : TONE_CLASS.neutral,
      "@max-[358px]:size-[19px] @max-[212px]:size-[17px]")
    : "inline-flex shrink-0 rounded-sm text-foreground-icon-tertiary";
  const content = (
    <>
      <Icon aria-hidden className={!status || status === "detached" ? "size-3.5 shrink-0" : ICON_CLASS} />
      {status && <span className="truncate @max-[358px]:sr-only">{label}</span>}
    </>
  );
  if (!details) return <span className={classes}>{content}</span>;
  return (
    <PinnableTooltipButton
      label={t("worktree.badgeDetails", { status: label })}
      description={details}
      placement="right"
      className={cx(classes, DETAILS_CLASS)}
    >
      {content}
    </PinnableTooltipButton>
  );
}

export function WorktreePrBadge({ number, details }: { number: number; details: string }) {
  const { t } = useTranslation();
  const label = t("worktree.prBadge", { number });
  return (
    <PinnableTooltipButton
      label={t("worktree.badgeDetails", { status: label })}
      description={details}
      placement="right"
      className={cx(DETAILS_CLASS,
        "max-w-1/3 shrink-0 truncate rounded-sm bg-status-purple-background px-1 py-px text-caption-2-medium text-status-purple-text tabular-nums")}
    >
      <span className="@min-[416px]:hidden">{t("worktree.prBadgeShort", { number })}</span>
      <span className="hidden @min-[416px]:inline">{label}</span>
    </PinnableTooltipButton>
  );
}

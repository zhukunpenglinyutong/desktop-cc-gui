import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import Check from "lucide-react/dist/esm/icons/check";
import TriangleAlert from "lucide-react/dist/esm/icons/triangle-alert";
import { DropdownGroup, DropdownItem } from "@/components/base/dropdown/dropdown";
import { cx } from "@/utils/cx";
import { TRANSLATION_LANGUAGES } from "./languages";
import { describeExecution, openTranslationSettings } from "./execution-view";
import type { TranslationFreshness } from "./store";
import type { TranslationExecutionResolution } from "./execution";

/** 菜单底部：用哪个模型 + 「翻译设置…」入口。 */
export function ModelFooter({
  resolution,
  extra,
  onNavigate,
}: {
  resolution: TranslationExecutionResolution;
  extra?: ReactNode;
  /** 跳转前先关菜单（菜单浮层不会随路由切换自己消失）。 */
  onNavigate: () => void;
}) {
  const { t } = useTranslation();
  return (
    <>
      <p
        className={cx(
          "px-2 text-caption-1-regular",
          resolution.execution ? "text-text-tertiary" : "text-text-warning-primary",
        )}
      >
        {describeExecution(resolution, t)}
        {extra}
      </p>
      <DropdownItem
        className="px-2 py-1.5 text-body-2-medium"
        onSelect={() => {
          onNavigate();
          openTranslationSettings();
        }}
      >
        {t("plugins.hub.translate.openSettings")}
      </DropdownItem>
    </>
  );
}

export function StatusBadge({ freshness, label }: { freshness: TranslationFreshness; label?: string }) {
  const { t } = useTranslation();
  return freshness === "fresh" ? (
    <span className="flex shrink-0 items-center gap-1 text-caption-1-regular text-text-tertiary">
      <Check className="size-3.5" aria-hidden />
      {label ?? t("plugins.hub.translate.cached")}
    </span>
  ) : (
    <span className="flex shrink-0 items-center gap-1 text-caption-1-regular text-text-warning-primary">
      <TriangleAlert className="size-3.5" aria-hidden />
      {label ?? t("plugins.hub.translate.stale")}
    </span>
  );
}

// Both menus use the same availability and selection affordances. The
// single-plugin menu shows freshness, while the list menu shows totals.
export interface LanguageChoice {
  selected: boolean;
  blocked: boolean;
  preferred?: boolean;
  status: ReactNode;
}

export function LanguageChoices({
  label, select, choice,
}: {
  label: string;
  select: (code: string) => void;
  choice: (code: string) => LanguageChoice;
}) {
  return (
    <DropdownGroup label={label}>
      {TRANSLATION_LANGUAGES.map(({ code, name }) => {
        const { selected, blocked, preferred, status } = choice(code);
        return (
          <DropdownItem
            key={code}
            selected={selected}
            onSelect={blocked ? undefined : () => select(code)}
            className={cx(
              "justify-between px-2 py-1.5",
              blocked && "cursor-not-allowed opacity-50",
              preferred && "font-medium",
            )}
          >
            <span className="truncate">{name}</span>
            {status}
          </DropdownItem>
        );
      })}
    </DropdownGroup>
  );
}

export function ListCount({ fresh, stale, total }: { fresh: number; stale: number; total: number }) {
  const { t } = useTranslation();
  if (fresh + stale === 0) return null;
  return (
    <span
      className={cx(
        "shrink-0 text-caption-1-regular tabular-nums",
        stale > 0 ? "text-text-warning-primary" : "text-text-tertiary",
      )}
    >
      {stale > 0
        ? t("plugins.hub.translate.listCountStale", { done: fresh, total, stale })
        : t("plugins.hub.translate.listCount", { done: fresh, total })}
    </span>
  );
}

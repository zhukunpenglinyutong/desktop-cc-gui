import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { cx } from "@/utils/cx";

export function TaskPromptBubble({ prompt }: { prompt: string }) {
  const { t } = useTranslation();
  const id = useId();
  const [expanded, setExpanded] = useState(false);
  const long = prompt.length > 160 || prompt.split("\n", 5).length > 4;
  return (
    <section
      aria-label={t("subagents.detailInstruction")}
      className="ml-5 max-w-2xl self-end rounded-xl border border-button-ghost-background bg-pill-tab-blue-selected-background px-3 py-2 sm:ml-10"
    >
      <p id={id} className={cx(
        "text-body-2-regular whitespace-pre-wrap text-text-primary [overflow-wrap:anywhere] select-text",
        long && !expanded && "line-clamp-4",
      )}>
        {prompt}
      </p>
      {long && (
        <button
          type="button"
          aria-controls={id}
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
          className="mt-1 inline-flex cursor-pointer items-center gap-1 rounded text-caption-1-medium text-button-ghost-foreground outline-none hover:underline focus-visible:ring-2 focus-visible:ring-border-focus-ring"
        >
          <ChevronRight className={cx("size-3 transition-transform duration-150 motion-reduce:transition-none", expanded && "rotate-90")} aria-hidden />
          {t(expanded ? "subagents.collapsePrompt" : "subagents.expandPrompt")}
        </button>
      )}
    </section>
  );
}

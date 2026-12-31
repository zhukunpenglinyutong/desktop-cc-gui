import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { useReducedMotion } from "motion/react";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { Collapsible } from "@/components/application/collapsible/collapsible";
import { cx } from "@/utils/cx";
import type { MemoryCitation } from "../codex-memory-citation";

export function MemoryCitationDisclosure({ citation }: { citation: MemoryCitation }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const panelId = useId();
  const reduceMotion = useReducedMotion() ?? false;

  return (
    <div data-memory-citation className="mt-2 text-text-secondary">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={panelId}
        onClick={() => setOpen((current) => !current)}
        className="inline-flex cursor-pointer items-center gap-1 rounded-md text-caption-1-medium hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring"
      >
        <ChevronRight className={cx("size-3.5 transition-transform duration-150 motion-reduce:transition-none", open && "rotate-90")} aria-hidden />
        {t("chat.memoryCitation")}
        {citation.entries.length > 0 && <span>({citation.entries.length})</span>}
      </button>
      <Collapsible open={open} seconds={reduceMotion ? 0 : 0.2}>
        <div id={panelId} aria-hidden={!open} className="mt-2 flex flex-col gap-2 text-caption-1-regular">
          {citation.entries.length > 0 && (
            <ul className="flex flex-col gap-2">
              {citation.entries.map((entry, index) => {
                const match = /^(.*:\s*\d+\s*-\s*\d+)\s*\|note=\[([\s\S]*)\]$/.exec(entry);
                return (
                  <li key={index} className="flex flex-col gap-0.5 break-all">
                    <span>{match?.[1] ?? entry}</span>
                    {match?.[2] && <span className="text-text-tertiary">{match[2]}</span>}
                  </li>
                );
              })}
            </ul>
          )}
          {citation.rolloutIds.length > 0 && (
            <div className="flex flex-col gap-1 break-all">
              <span>{t("chat.memoryCitationRecords")}</span>
              {citation.rolloutIds.map((id, index) => <code key={index}>{id}</code>)}
            </div>
          )}
          {citation.entries.length === 0 && citation.rolloutIds.length === 0 && <span>{t("chat.memoryCitationEmpty")}</span>}
        </div>
      </Collapsible>
    </div>
  );
}

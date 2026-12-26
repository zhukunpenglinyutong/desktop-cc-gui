import { useCallback, useEffect, useId, useState, type ReactNode } from "react";
import { useReducedMotion } from "motion/react";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { Collapsible } from "@/components/application/collapsible/collapsible";
import { cx } from "@/utils/cx";

const COLLAPSE_MS = 180;

export function SwimlaneDisclosure({ summary, children, defaultOpen = false }: {
  summary: ReactNode;
  children: ReactNode;
  defaultOpen?: boolean;
}) {
  const id = useId();
  const [open, setOpen] = useState(defaultOpen);
  const [mounted, setMounted] = useState(defaultOpen);
  const reduceMotion = useReducedMotion();
  useEffect(() => {
    if (open || !mounted) return;
    const timer = window.setTimeout(() => setMounted(false), reduceMotion ? 0 : COLLAPSE_MS);
    return () => window.clearTimeout(timer);
  }, [open, mounted, reduceMotion]);

  const setInert = useCallback((node: HTMLDivElement | null) => {
    if (node) node.inert = !open;
  }, [open]);

  return (
    <div className="min-w-0">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={id}
        onClick={() => {
          setOpen(!open);
          setMounted(true);
        }}
        className="flex min-h-7 w-full min-w-0 cursor-pointer items-center gap-2 rounded-md px-2 py-1 text-left text-caption-1-medium text-text-secondary outline-none hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring"
      >
        {summary}
        <ChevronRight className={cx("size-3 shrink-0 text-foreground-icon-tertiary transition-transform duration-150 motion-reduce:transition-none", open && "rotate-90")} aria-hidden />
      </button>
      <Collapsible open={open} seconds={reduceMotion ? 0 : COLLAPSE_MS / 1000}>
        <div id={id} ref={setInert} aria-hidden={!open || undefined}>
          {mounted && children}
        </div>
      </Collapsible>
    </div>
  );
}

import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import Terminal from "lucide-react/dist/esm/icons/terminal";
import Wrench from "lucide-react/dist/esm/icons/wrench";
import { LiveElapsed } from "@/features/chat/components/LiveElapsed";
import type { MainFlowStepState } from "@/features/chat/components/agent-task-steps";
import { SwimlaneDisclosure } from "./SwimlaneDisclosure";
import { SwimlaneStatusIcon } from "./SwimlaneStatusIcon";

export interface InspectorTool {
  key: string;
  label: string;
  target?: string;
  command?: string;
  args?: unknown;
  stdout?: string;
  stderr?: string;
  result?: unknown;
  state?: MainFlowStepState;
  startedAtMs?: number;
  endedAtMs?: number;
}

export function RunToolGroup({ tools, label, defaultOpen, action }: {
  tools: InspectorTool[];
  label?: string;
  defaultOpen?: boolean;
  action?: ReactNode;
}) {
  const { t } = useTranslation();
  const single = tools.length === 1 ? tools[0] : undefined;
  const failures = tools.filter((tool) => tool.state === "failed").length;
  const state = failures ? "failed" : tools.some((tool) => tool.state === "active") ? "active"
    : tools.every((tool) => tool.state === "complete") ? "complete" : undefined;
  const allCommands = tools.every((tool) => Boolean(tool.command));
  const Icon = allCommands ? Terminal : Wrench;
  const title = label ?? single?.label ?? t(allCommands ? "subagents.commandGroup" : "subagents.toolGroup");
  const summary = (
    <>
      <Icon className="size-3.5 shrink-0 text-foreground-icon-tertiary" aria-hidden />
      <span className="min-w-0 flex-1 truncate text-text-primary" title={title}>
        {title}
        {single?.target && <span className="ml-2 font-normal text-text-secondary" title={single.target}>{single.target}</span>}
      </span>
      {single?.startedAtMs !== undefined && (
        <span className="shrink-0 tabular-nums text-text-tertiary">
          <LiveElapsed startedAtMs={single.startedAtMs} endedAtMs={single.endedAtMs ?? single.startedAtMs} active={single.state === "active"} />
        </span>
      )}
      {failures > 0 ? (
        <span className="shrink-0 rounded-full bg-background-tertiary-error px-1.5 py-0.5 text-caption-2-medium tabular-nums text-text-error-primary">
          {t("subagents.toolFailures", { count: failures })}
        </span>
      ) : state && (
        <>
          <SwimlaneStatusIcon state={state} />
          <span className="sr-only">{t(`subagents.status.${state}`)}</span>
        </>
      )}
    </>
  );

  const hasDetails = tools.length > 1 || tools.some((tool) =>
    tool.command || tool.args != null || tool.stdout || tool.stderr || tool.result != null);
  return (
    <div className="min-w-0 rounded-lg border border-separator-border bg-background-primary-default">
      {hasDetails ? (
        <SwimlaneDisclosure summary={summary} defaultOpen={defaultOpen}>
          <ol className="space-y-2 px-2 pb-2">
            {tools.map((tool) => (
              <li key={tool.key} className="min-w-0 space-y-2">
                {!single && (
                  <div className="flex items-center gap-2 pt-1 text-caption-1-medium text-text-secondary">
                    {tool.state && <SwimlaneStatusIcon state={tool.state} />}
                    <span className="min-w-0 truncate" title={tool.label}>{tool.label}</span>
                  </div>
                )}
                <OutputBlock label={t("subagents.detailCommand")} value={tool.command} />
                <OutputBlock label={t("subagents.detailArgs")} value={tool.args} />
                <OutputBlock label={t("subagents.stdout")} value={tool.stdout} />
                <OutputBlock label={t("subagents.stderr")} value={tool.stderr} />
                <OutputBlock label={t("subagents.detailResult")} value={tool.result} />
              </li>
            ))}
          </ol>
        </SwimlaneDisclosure>
      ) : (
        <div className="flex min-h-7 items-center gap-2 px-2 py-1 text-caption-1-medium">{summary}</div>
      )}
      {action && <div className="px-2 pb-1.5">{action}</div>}
    </div>
  );
}

function OutputBlock({ label, value }: { label: string; value: unknown }) {
  if (value == null || value === "") return null;
  // These are transcript values. React renders the contents as plain text.
  const text = typeof value === "string" ? value : JSON.stringify(value, null, 2);
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <span className="text-caption-2-medium text-text-tertiary">{label}</span>
      <pre
        tabIndex={0}
        aria-label={label}
        className="max-h-36 overflow-auto overscroll-contain rounded-md bg-background-secondary-default px-2 py-1.5 font-mono text-caption-1-regular whitespace-pre-wrap text-text-secondary outline-none [overflow-wrap:anywhere] select-text focus-visible:ring-2 focus-visible:ring-border-focus-ring"
      >
        {text}
      </pre>
    </div>
  );
}

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Eye from "lucide-react/dist/esm/icons/eye";
import X from "lucide-react/dist/esm/icons/x";
import Bot from "lucide-react/dist/esm/icons/bot";
import { Button } from "@/components/base/buttons/button";
import { ConfirmDialog, ModalShell } from "@/components/dialogs";
import { Input } from "@/components/base/input/input";
import { TextArea } from "@/components/base/input/textarea";
import { cx } from "@/utils/cx";
import { BotAvatarView } from "@/features/bots/bot-avatar";
import { refreshBotBlocks } from "@/features/bots/selected-bot";
import { useBotStore } from "@/features/bots/bot-store";
import { useChatStore } from "@/features/chat/store";
import type { BotConfig } from "@/lib/ipc";
import { BotAvatarStudio } from "./bot-avatar-studio";
import { BotPromptPreview } from "./bot-prompt-preview";
import {
  CapabilitiesSection,
  PlannedSection,
  ProseSection,
} from "./bot-editor-sections";
import { MemorySection } from "./memory-section";
import { isPlannedTab } from "./bot-concept-model";

/** Debounce before an edit is written to disk (typing feels instant, the
 *  file is not rewritten per keystroke). */
const AUTOSAVE_MS = 600;

/** 运行后端 / 定时任务 / 协作 暂时不进页签栏：分区实现和概念图都还在，等它们
 *  真能用时把这里改回 true 即可。记忆已在「核心闭环」范围内，页签常驻
 *  （见 `visibleTabs`）。 */
const SHOW_PLANNED_TABS = false;

type TabId =
  | "soul"
  | "rules"
  | "capabilities"
  | "runtime"
  | "memory"
  | "routines"
  | "collab";

/** One identity row: the vendored editor's 96px label column, 52px tall. */
function IdRow({
  label,
  htmlFor,
  tall,
  children,
}: {
  label: string;
  htmlFor: string;
  /** Description rows get the extra 82px height the block uses for the textarea. */
  tall?: boolean;
  children: React.ReactNode;
}) {
  return (
    <div
      className={cx(
        "grid grid-cols-[96px_minmax(0,1fr)] items-center gap-2 border-b border-separator-border pr-2.5 pl-3 last:border-b-0",
        tall ? "min-h-[82px] items-start py-2.5" : "h-[52px]",
      )}
    >
      <label
        htmlFor={htmlFor}
        className={cx("text-body-2-regular text-text-secondary", tall && "pt-1")}
      >
        {label}
      </label>
      {children}
    </div>
  );
}

type SaveState =
  | { kind: "idle" }
  | { kind: "saving" }
  | { kind: "saved"; at: number }
  | { kind: "error"; message: string };

/** Every editable field the backend accepts. Sent as a whole patch: the
 *  backend validates the full shape anyway, and a partial patch would need a
 *  per-field dirty map that adds nothing here. */
function draftPatch(current: BotConfig) {
  return {
    name: current.name,
    slug: current.slug,
    title: current.title ?? "",
    description: current.description ?? "",
    avatar: current.avatar,
    soul: current.soul,
    instructions: current.instructions,
    capabilities: current.capabilities,
    runtime: current.runtime,
    memory: current.memory,
    pinned: current.pinned,
    hidden: current.hidden,
  };
}

/** Debounced persistence for the editor draft. Edits land in `draft`; a timer
 *  writes them to the store, and leaving the editor flushes early. The draft,
 *  not the store, is what the fields render — otherwise a store refresh would
 *  fight the caret. */
function useBotEditorDraft(bot: BotConfig) {
  const { i18n } = useTranslation();
  const [draft, setDraft] = useState(bot);
  const [save, setSave] = useState<SaveState>({ kind: "idle" });
  const writer = useRef({
    latest: bot,
    dirty: false,
    active: true,
    timer: 0,
    writing: null as Promise<boolean> | null,
  });

  // One writer per editor. Concurrent close/timer callers await the same
  // operation and only a newer draft can cause another write.
  const flush = useCallback(async function writeLatest(): Promise<boolean> {
    const state = writer.current;
    window.clearTimeout(state.timer);
    if (state.writing) return state.writing;
    if (!state.dirty) return true;
    const current = state.latest;
    if (state.active) setSave({ kind: "saving" });
    const pending = useBotStore.getState().update(current.id, draftPatch(current))
      .then((updated) => {
        if (!updated) throw new Error(i18n.t("settings.botSaveMissing"));
        if (current !== state.latest) return true;
        state.dirty = false;
        // Adopt normalized fields only for the exact draft the backend saw.
        state.latest = {
          ...current,
          slug: updated.slug,
          avatar: updated.avatar,
          updatedAt: updated.updatedAt,
        };
        if (state.active) {
          setDraft(state.latest);
          setSave({ kind: "saved", at: Date.now() });
        }
        return true;
      })
      .catch((error: unknown) => {
        if (state.active && current === state.latest) {
          setSave({ kind: "error", message: error instanceof Error ? error.message : String(error) });
        }
        return false;
      })
      .then((saved): boolean | Promise<boolean> => {
        state.writing = null;
        if (state.dirty && current !== state.latest) return writeLatest();
        return saved;
      });
    state.writing = pending;
    return pending;
  }, [i18n]);

  const applyLocal = useCallback((patch: Partial<BotConfig>) => {
    const state = writer.current;
    state.latest = { ...state.latest, ...patch };
    state.dirty = true;
    setDraft(state.latest);
    setSave({ kind: "saving" });
    window.clearTimeout(state.timer);
    state.timer = window.setTimeout(() => void flush(), AUTOSAVE_MS);
  }, [flush]);

  useEffect(() => {
    const state = writer.current;
    state.active = true;
    return () => {
      state.active = false;
      void flush();
    };
  }, [flush]);

  const discard = () => { writer.current.dirty = false; };
  return { draft, save, applyLocal, flush, discard, dirty: () => writer.current.dirty };
}

/** Autosave status line (saving / saved at hh:mm / error). */
function SaveIndicator({ save }: { save: SaveState }) {
  const { t } = useTranslation();
  const label =
    save.kind === "saving"
      ? t("settings.botSaving")
      : save.kind === "error"
        ? t("settings.botSaveFailed", { message: save.message })
        : save.kind === "saved"
          ? t("settings.botSaved", {
              time: new Date(save.at).toLocaleTimeString(undefined, {
                hour: "2-digit",
                minute: "2-digit",
              }),
            })
          : t("settings.botSavedIdle");
  return (
    <span
      role="status"
      className={cx(
        "ml-auto shrink-0 text-caption-1-regular",
        save.kind === "error" ? "text-text-error-primary" : "text-text-tertiary",
      )}
    >
      {label}
    </span>
  );
}

/**
 * Bot editor dialog, opened from the list. A modal (not a full-bleed page):
 * the list stays one Esc away, and the same shell every other dialog uses
 * brings the backdrop, focus trap and outside-press dismissal. The identity
 * column answers "who is this" at every moment, the tabs answer
 * "what does it do".
 *
 * Saves are automatic: edits land in `draft`, and a debounced write patches
 * the store. The draft, not the store, is what the fields render — otherwise a
 * store refresh would fight the caret.
 */
/** Identity column: avatar studio plus the four stored identity fields.
 *
 *  常驻左栏，切到任何分区都不会丢。字段行沿用 BoardUI agent editor 的 96px
 *  标签列 + 52px 行高，和真组件同一种节奏；400px 的栏宽留给输入框约 250px。
 *  这一栏自己是滚动容器，子块一律 `shrink-0`：不写的话弹性收缩会把 239px 的
 *  身份卡片压到 63px（它带 `overflow-hidden`，于是被剪掉而不是顶开滚动条），
 *  整栏 scrollHeight 等于 clientHeight，滚也滚不动。滚动条不画
 *  （`scrollbar-none`）：11px 的轨道贴在手边的分隔线上，看起来像第二条竖线，
 *  而设置页本身的内容列（settings-shell）和页签条也都是这个做法。 */
function BotIdentityPanel({
  bot,
  onChange,
}: {
  bot: BotConfig;
  onChange: (patch: Partial<BotConfig>) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="scrollbar-none flex w-[400px] shrink-0 flex-col gap-4 overflow-y-auto border-r border-separator-border bg-background-secondary-default p-4">
      <div className="shrink-0">
        <BotAvatarStudio
          avatar={bot.avatar}
          seed={bot.id}
          onChange={(avatar) => onChange({ avatar })}
        />
      </div>

      <div className="flex shrink-0 flex-col overflow-hidden rounded-2xl bg-background-primary-default">
        <IdRow label={t("settings.agentName")} htmlFor="bot-name">
          <Input
            id="bot-name"
            size="small"
            value={bot.name}
            onChange={(name) => onChange({ name })}
            maxLength={64}
            aria-label={t("settings.agentName")}
          />
        </IdRow>
        <IdRow label={t("settings.botTitleLabel")} htmlFor="bot-title">
          <Input
            id="bot-title"
            size="small"
            value={bot.title ?? ""}
            onChange={(title) => onChange({ title })}
            maxLength={48}
            placeholder={t("settings.botTitlePlaceholder")}
            aria-label={t("settings.botTitleLabel")}
          />
        </IdRow>
        <IdRow label={t("settings.botDescriptionLabel")} htmlFor="bot-description" tall>
          <TextArea
            id="bot-description"
            value={bot.description ?? ""}
            onChange={(description) => onChange({ description })}
            rows={2}
            maxLength={200}
            placeholder={t("settings.botDescriptionPlaceholder")}
            aria-label={t("settings.botDescriptionLabel")}
            // The vendored block's own sizing: a fixed 62px field inside
            // the 82px row, no drag handle (it would escape the rounded
            // card it sits in).
            fieldClassName="h-[62px]"
            inputClassName="resize-none"
          />
        </IdRow>
        <IdRow label={t("settings.botSlugLabel")} htmlFor="bot-slug">
          <div className="flex items-center gap-1">
            <span className="text-body-2-regular text-text-tertiary">@</span>
            <Input
              id="bot-slug"
              size="small"
              value={bot.slug}
              onChange={(slug) => onChange({ slug })}
              maxLength={48}
              aria-label={t("settings.botSlugLabel")}
            />
          </div>
        </IdRow>
      </div>

      <div className="flex shrink-0 flex-col gap-1 text-caption-1-regular text-text-tertiary">
        <p>{t("settings.botTitleHint")}</p>
        <p>{t("settings.botDescriptionHint")}</p>
        <p>{t("settings.botSlugHint")}</p>
      </div>

      <p className="mt-auto shrink-0 text-caption-1-regular text-text-quaternary">
        {t("settings.botMetaLine", {
          date: new Date(bot.createdAt).toLocaleDateString(),
        })}
        <br />
        {t("settings.botSchemaLine", { version: bot.schemaVersion })}
      </p>
    </div>
  );
}

function EditorTabs({ tab, setTab }: { tab: TabId; setTab: (tab: TabId) => void }) {
  const { t } = useTranslation();
  const tabs: Array<{ id: TabId; label: string; planned?: boolean }> = useMemo(() => {
    const all: Array<{ id: TabId; label: string; planned?: boolean }> = [
      { id: "soul", label: t("settings.botTabSoul") },
      { id: "rules", label: t("settings.botTabRules") },
      { id: "capabilities", label: t("settings.botTabCapabilities") },
      // 记忆已上线，不再带 planned 标记；其余三个仍是概念图。
      { id: "memory", label: t("settings.botTabMemory") },
      { id: "runtime", label: t("settings.botTabRuntime"), planned: true },
      { id: "routines", label: t("settings.botTabRoutines"), planned: true },
      { id: "collab", label: t("settings.botTabCollab"), planned: true },
    ];
    return SHOW_PLANNED_TABS ? all : all.filter((entry) => !entry.planned);
  }, [t]);
  return (
    <div
      role="tablist"
      className="scrollbar-none flex shrink-0 items-center gap-1 overflow-x-auto border-b border-separator-border px-4 py-2"
    >
      {tabs.map((entry) => (
        <button
          key={entry.id}
          id={`bot-tab-${entry.id}`}
          role="tab"
          type="button"
          aria-selected={tab === entry.id}
          aria-controls={`bot-tabpanel-${entry.id}`}
          onClick={() => setTab(entry.id)}
          className={cx(
            "flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full px-3 py-1.5 text-body-2-regular",
            "outline-none transition-colors focus-visible:ring-2 focus-visible:ring-border-focus-ring",
            tab === entry.id
              ? "bg-background-tertiary-default text-text-primary"
              : "text-text-tertiary hover:text-text-primary",
          )}
        >
          {entry.label}
          {entry.planned && (
            <span className="text-caption-1-regular text-text-quaternary">
              {t("settings.botComingSoon")}
            </span>
          )}
        </button>
      ))}
    </div>
  );
}

function EditorContent({ draft, applyLocal, tab }: {
  draft: BotConfig;
  applyLocal: (patch: Partial<BotConfig>) => void;
  tab: TabId;
}) {
  const { t } = useTranslation();
  const engines = useChatStore((s) => s.engines);
  return (
    <div
      id={`bot-tabpanel-${tab}`}
      role="tabpanel"
      aria-labelledby={`bot-tab-${tab}`}
      className="scrollbar-none min-h-0 flex-1 overflow-y-auto px-4 py-5"
    >
      <div className="mx-auto flex w-full max-w-[680px] flex-col gap-4">
        {(tab === "soul" || tab === "rules") && (
          <ProseSection
            kind={tab === "soul" ? "soul" : "instructions"}
            bot={draft}
            onChange={(patch) => applyLocal(patch)}
          />
        )}
        {tab === "capabilities" && (
          <CapabilitiesSection
            bot={draft}
            onChange={(patch) => applyLocal(patch)}
          />
        )}
        {tab === "memory" && (
          <MemorySection
            bot={draft}
            engines={engines}
            onChange={(patch) => applyLocal(patch)}
          />
        )}
        {isPlannedTab(tab) && (
          <PlannedSection tab={tab} avatar={draft.avatar} name={draft.name} />
        )}
        <div className="flex items-start gap-2 rounded-2lg border border-separator-border bg-background-secondary-default px-3 py-2.5 text-caption-1-regular text-text-tertiary">
          <Bot className="mt-0.5 size-3.5 shrink-0" aria-hidden />
          <p>{t("settings.botEditorFooter")}</p>
        </div>
      </div>
    </div>
  );
}

function EditorHeader({ draft, save, setPreviewOpen, close, discard }: {
  draft: BotConfig;
  save: SaveState;
  setPreviewOpen: React.Dispatch<React.SetStateAction<boolean>>;
  close: () => void;
  discard: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex shrink-0 items-center gap-3 border-b border-separator-border px-4 py-2.5">
      <span className="flex min-w-0 items-center gap-2">
        <BotAvatarView avatar={draft.avatar} seed={draft.id} size={22} />
        <span className="truncate text-body-medium text-text-primary">{draft.name}</span>
        <span className="shrink-0 rounded-md bg-background-tertiary-default px-1.5 py-0.5 text-caption-1-regular text-text-tertiary">
          {draft.source === "builtin"
            ? t("settings.botSourceBuiltIn")
            : t("settings.botSourceCustom")}
        </span>
      </span>
      <SaveIndicator save={save} />
      {save.kind === "error" && (
        <Button size="small" variant="secondary" onClick={discard}>
          {t("git.discard")}
        </Button>
      )}
      <Button
        size="small"
        variant="secondary"
        leadingIcon={Eye}
        onClick={() => setPreviewOpen((open) => !open)}
      >
        {t("settings.botPreviewToggle")}
      </Button>
      <button
        type="button"
        aria-label={t("common.close")}
        title={t("common.close")}
        onClick={close}
        className="flex size-6 shrink-0 cursor-pointer items-center justify-center rounded-full bg-background-tertiary-default text-foreground-icon-secondary transition-colors hover:bg-background-tertiary-hover hover:text-foreground-icon-primary"
      >
        <X className="size-4" aria-hidden />
      </button>
    </div>
  );
}

export function BotEditor({
  bot,
  onBack,
}: {
  bot: BotConfig;
  /** Close the dialog. `saved` tells the list whether to mention the write. */
  onBack: (saved: boolean) => void;
}) {
  const { t } = useTranslation();
  const { draft, save, applyLocal, flush, discard, dirty } = useBotEditorDraft(bot);
  const [tab, setTab] = useState<TabId>("soul");
  const [previewOpen, setPreviewOpen] = useState(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const closing = useRef(false);

  const close = async () => {
    if (closing.current) return;
    closing.current = true;
    const changed = dirty();
    if (!changed || await flush()) onBack(changed);
    else closing.current = false;
  };

  return (
    <ModalShell
      label={t("settings.botEditorTitle", { name: draft.name })}
      onClose={close}
      className="h-[min(780px,90vh)] w-[min(1180px,94vw)] overflow-hidden rounded-2xl p-0"
      dialogClassName="flex h-full min-h-0 flex-col"
    >
      <EditorHeader
        draft={draft}
        save={save}
        setPreviewOpen={setPreviewOpen}
        close={close}
        discard={() => setConfirmDiscard(true)}
      />

      <div className="relative flex min-h-0 flex-1">
        <BotIdentityPanel bot={draft} onChange={applyLocal} />

        {/* 分区内容 */}
        <div className="flex min-w-0 flex-1 flex-col">
          <EditorTabs tab={tab} setTab={setTab} />
          <EditorContent tab={tab} draft={draft} applyLocal={applyLocal} />
        </div>

        {previewOpen && (
          <BotPromptPreview
            bot={draft}
            onClose={() => setPreviewOpen(false)}
            onRefreshContext={() => refreshBotBlocks(draft.id)}
          />
        )}
      </div>
      {confirmDiscard && (
        <ConfirmDialog
          danger
          message={t("git.discardConfirm", { path: draft.name || bot.name })}
          confirmLabel={t("git.discard")}
          onCancel={() => setConfirmDiscard(false)}
          onConfirm={() => {
            discard();
            onBack(false);
          }}
        />
      )}
    </ModalShell>
  );
}

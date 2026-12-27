import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Search from "lucide-react/dist/esm/icons/search";
import { cx } from "@/utils/cx";
import { commandRegistry, useRegistry } from "@ccgui/plugin-sdk";
import type { CommandDef } from "@ccgui/plugin-sdk";
// Side-effect import: registers the builtin commands into commandRegistry.
import "./builtins";
import { registerShortcutHandler } from "@/features/shortcuts/runtime";
import { useImeComposition } from "@/hooks/use-ime-composition";
import { isModalDialogOpen, hideModalDialog, showModalDialog } from "@/lib/engine-compat";

/**
 * Command palette (plan §4.2 #9). ⌘K / Ctrl+K toggles it from anywhere
 * (window-level keydown, so it works in the web build and the desktop shell);
 * Esc or a backdrop click closes it.
 *
 * The palette is a pure projection of commandRegistry — builtin commands
 * (./builtins) and plugin commands (ctx.ui.registerCommand) share the one
 * data source, so a plugin command appears the moment it is registered.
 * Matching is a case-insensitive substring test over title() + keywords();
 * both are thunks resolved at render time so a language flip re-titles rows.
 */

interface CommandMatch {
  def: CommandDef;
  title: string;
  keywords: string[];
}

function useCommandMatches(query: string) {
  const { i18n } = useTranslation();
  const commands = useRegistry(commandRegistry);
  return useMemo<CommandMatch[]>(() => {
    const resolved = commands.map((def) => ({
      def,
      title: def.title(),
      keywords: def.keywords?.() ?? [],
    }));
    const q = query.trim().toLowerCase();
    if (!q) return resolved;
    return resolved.filter(
      ({ title, keywords }) =>
        title.toLowerCase().includes(q) ||
        keywords.some((keyword) => keyword.toLowerCase().includes(q)),
    );
    // Titles/keywords are i18n thunks — re-resolve on language flips.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [commands, query, i18n.language]);
}

function usePaletteDialog() {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const { ownsKey, inputProps, reset: resetComposition } = useImeComposition();
  const imeEscape = useRef(false);
  const releaseTimer = useRef<number>();
  const clearImeEscape = useCallback(() => {
    window.clearTimeout(releaseTimer.current);
    releaseTimer.current = undefined;
    imeEscape.current = false;
  }, []);

  // Palette toggle key lives in the shortcut runtime (default ⌘K,
  // configurable in Settings → Shortcuts).
  useEffect(
    () => registerShortcutHandler("commandPalette", () => setOpen((v) => !v)),
    [],
  );

  // Native <dialog>: keep the modal open state in sync with React state.
  // Declared before the focus effect below so showModal() runs first and the
  // input focus afterwards sticks; close() gives native focus restoration.
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open && !isModalDialogOpen(dialog)) showModalDialog(dialog);
    else if (!open && isModalDialogOpen(dialog)) hideModalDialog(dialog);
  }, [open]);

  // Fresh query + focus every time the palette opens.
  useEffect(() => {
    if (!open) return;
    setQuery("");
    setActiveIndex(0);
    inputRef.current?.focus();
    return () => {
      resetComposition();
      clearImeEscape();
    };
  }, [open, resetComposition, clearImeEscape]);

  // Backdrop press-to-close: with showModal() the dialog element itself is
  // the full-screen overlay, so a press whose target is the dialog (not its
  // panel contents) landed on the backdrop. Window-level listener keeps the
  // <dialog> free of interaction handlers (same pattern as ContextMenu).
  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      if (e.target === dialogRef.current) setOpen(false);
    };
    window.addEventListener("pointerdown", onPointerDown);
    return () => window.removeEventListener("pointerdown", onPointerDown);
  }, [open]);

  const handleKeyUp = () => {
    // WebKit may queue cancel behind keyup. A new keydown always wins immediately.
    if (imeEscape.current && releaseTimer.current === undefined) {
      releaseTimer.current = window.setTimeout(clearImeEscape, 0);
    }
  };

  return {
    open, setOpen, query, setQuery, activeIndex, setActiveIndex,
    dialogRef, inputRef, inputProps, ownsKey, imeEscape, clearImeEscape, handleKeyUp,
  };
}

function usePaletteNavigation(
  { open, setOpen, activeIndex, setActiveIndex, ownsKey, imeEscape, clearImeEscape }: ReturnType<typeof usePaletteDialog>,
  matches: CommandMatch[],
) {
  const listRef = useRef<HTMLDivElement>(null);
  // The filtered list can shrink under the cursor; clamp the active row.
  const active = Math.min(activeIndex, Math.max(0, matches.length - 1));

  // Several confirmations may reach the window before React closes the
  // dialog. Mouse and keyboard share a single execution per opening.
  const executed = useRef(false);
  useEffect(() => {
    if (open) executed.current = false;
  }, [open]);

  const runCommand = useCallback((def: CommandDef) => {
    if (!open || executed.current) return;
    executed.current = true;
    try {
      def.run();
    } catch (error) {
      executed.current = false;
      // A broken command must never take the palette down with it.
      console.error(`[commands] "${def.id}" failed`, error);
      return;
    }
    setOpen(false);
  }, [open, setOpen]);

  // Keyboard navigation lives on window too: Esc/↑/↓/Enter work regardless
  // of which element inside the palette currently holds focus.
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      // The browser can request native dialog dismissal after this keydown,
      // even if compositionend has already fired. Leave the key itself to the IME.
      if (imeEscape.current) clearImeEscape();
      if (ownsKey(e)) {
        imeEscape.current = e.key === "Escape" || e.code === "Escape";
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setOpen(false);
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveIndex((i) => Math.min(i + 1, Math.max(0, matches.length - 1)));
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveIndex((i) => Math.max(i - 1, 0));
      } else if (e.key === "Enter") {
        e.preventDefault();
        const match = matches[active];
        if (match) runCommand(match.def);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, matches, active, ownsKey, clearImeEscape, imeEscape, runCommand, setOpen, setActiveIndex]);

  // Keep the keyboard-highlighted row visible while arrowing through a
  // scrolled list.
  useEffect(() => {
    if (!open) return;
    listRef.current?.children[active]?.scrollIntoView?.({ block: "nearest" });
  }, [open, active]);

  return { listRef, active, runCommand };
}

export function CommandPalette() {
  const { t } = useTranslation();
  const dialog = usePaletteDialog();
  const {
    open, setOpen, query, setQuery, setActiveIndex, dialogRef, inputRef,
    inputProps, imeEscape, clearImeEscape, handleKeyUp,
  } = dialog;
  const matches = useCommandMatches(query);
  const { listRef, active, runCommand } = usePaletteNavigation(dialog, matches);

  return (
    <dialog
      ref={dialogRef}
      aria-label={t("commands.paletteTitle")}
      className={cx(
        "fixed inset-0 z-110 m-0 h-full max-h-none w-full max-w-none items-start justify-center bg-overlay-backdrop px-4 pt-[15vh]",
        open ? "flex" : "hidden",
      )}
      onKeyUp={handleKeyUp}
      onBlur={clearImeEscape}
      onCancel={(event) => {
        if (imeEscape.current && event.cancelable) {
          clearImeEscape();
          event.preventDefault();
          return;
        }
        setOpen(false);
      }}
    >
      <div className="w-[560px] max-w-full overflow-hidden rounded-2xl border border-border-button-default bg-background-primary-default shadow-dropdown">
        <div className="flex items-center gap-2 border-b border-separator-border px-3">
          <Search className="size-4 shrink-0 text-foreground-icon-tertiary" aria-hidden />
          <input
            ref={inputRef}
            {...inputProps}
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setActiveIndex(0);
            }}
            placeholder={t("commands.placeholder")}
            aria-label={t("commands.placeholder")}
            className="palette-search-field h-11 w-full bg-transparent text-body-medium text-text-primary outline-none placeholder:text-text-placeholder"
          />
        </div>
        <div ref={listRef} role="listbox" className="max-h-[320px] overflow-y-auto p-2">
          {matches.length === 0 ? (
            <div className="px-2 py-6 text-center text-body-medium text-text-secondary">
              {t("commands.empty")}
            </div>
          ) : (
            matches.map((match, index) => (
              <button
                key={match.def.id}
                type="button"
                role="option"
                aria-selected={index === active}
                onMouseEnter={() => setActiveIndex(index)}
                onClick={() => runCommand(match.def)}
                className={cx(
                  "flex w-full cursor-pointer items-center gap-2 rounded-2lg px-2 py-1.5 text-left outline-none transition-colors",
                  index === active && "bg-dropdown-item-hover-background",
                )}
              >
                <span className="truncate text-body-medium text-text-primary">{match.title}</span>
              </button>
            ))
          )}
        </div>
      </div>
    </dialog>
  );
}

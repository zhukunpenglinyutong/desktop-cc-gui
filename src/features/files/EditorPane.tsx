import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import CodeMirror from "@uiw/react-codemirror";
import { EditorSelection, type Extension } from "@codemirror/state";
import { LanguageDescription } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import ExternalLink from "lucide-react/dist/esm/icons/external-link";
import { useTranslation } from "react-i18next";
import type { FileContent } from "@/lib/ipc";
import { Button } from "@/components/base/buttons/button";
import { useIsDark } from "@/hooks/use-is-dark";
import { cx } from "@/utils/cx";
import { useActionFeedback } from "@/components/base/action-feedback";
import { CenteredSpinner, EmptyState } from "@/components/base/empty-state";
import { IS_MAC, isWeb } from "@/lib/platform";
import { fileName, useFilesStore } from "./store";
import type { OpenFileState } from "./store";
import { BinaryFileView, ImageFileView } from "./EditorFallbackViews";
import { EditorSearchPanel } from "./EditorSearchPanel";
import { SymbolNavigation } from "./symbols/SymbolNavigation";
import { sourceExtensions, symbolLinks } from "./symbols/syntax";
import { useEditorSearch } from "./useEditorSearch";
import { useEditorDraft } from "./useEditorDraft";
import { sessionKey, useChatStore } from "@/features/chat/store";
import { dismissCenterSurfaces } from "@/features/chat/center-surfaces";
import { focusComposerWhenVisible } from "@/features/chat/focus-composer";
import { composerBridgeRef } from "@/features/chat/split/composer-bridge";
import { workspaceRelativePrefix } from "./file-search";
import { formatTextReference, isTextReferencePath } from "./text-reference";
import { FileEditorHeader, FilePaneControls } from "./FileEditorHeader";
import { HtmlPreview } from "./HtmlPreview";
import { MarkdownPreview } from "./MarkdownPreview";
import {
  canPreviewFile,
  isHtmlFile,
  isMarkdownFile,
  opensInPreview,
  type EditorViewMode,
} from "./editor-view-mode";
import { forgetPreviewScroll } from "./preview-scroll-memory";
import { usePreviewScrollMemory } from "./usePreviewScrollMemory";
import { EditorView, lineNumbers, type ViewUpdate } from "@codemirror/view";
import { FONT_CHANGE_EVENT } from "@/features/settings/font";
import { TYPOGRAPHY_CHANGE_EVENT } from "@/features/settings/interface-typography";

const CM_BASIC_SETUP = { foldGutter: false, highlightActiveLine: true };
const CM_LINE_SELECTION = lineNumbers({
  domEventHandlers: {
    mousedown(view, block, event) {
      if ((event as MouseEvent).button !== 0) return false;
      const line = view.state.doc.lineAt(block.from);
      const end = line.to < view.state.doc.length ? line.to + 1 : line.to;
      view.focus();
      view.dispatch({ selection: { anchor: line.from, head: end }, userEvent: "select.pointer" });
      return true;
    },
  },
});

export function EditorPane({ path, visible = true }: { path: string; visible?: boolean }) {
  const entry = useFilesStore((s) => s.fileStates[path]);
  const [wordWrap, setWordWrap] = useState(false);
  const [viewMode, setViewMode] = useState<{ path: string; mode: EditorViewMode } | null>(null);
  const name = entry?.name ?? fileName(path);
  const defaultViewMode = canPreviewFile(name, !isWeb) && opensInPreview(name) ? "preview" : "edit";

  // A rename can turn Markdown into HTML. Never inherit permission to
  // render a different path's scripts from an earlier preview.
  const mode = viewMode?.path === path ? viewMode.mode : defaultViewMode;
  const changeViewMode = useCallback((mode: EditorViewMode) => setViewMode({ path, mode }), [path]);
  useLayoutEffect(() => {
    setViewMode((current) => current?.path === path ? current : null);
  }, [path]);

  if (!entry?.content || entry.loading || entry.error) {
    return (
      <>
        <div className="flex h-10 shrink-0 items-center gap-2 border-b border-border-button-default px-3">
          <span className="flex-1 truncate text-body-medium text-text-primary" title={path}>{name}</span>
          <FilePaneControls />
        </div>
        {!entry?.loading && entry?.error
          ? <FileLoadError key={`${path}:${entry.error}`} path={path} entry={entry} />
          : <CenteredSpinner />}
      </>
    );
  }
  // Remount the editor draft on reload while keeping the view mode above it.
  return (
    <FileEditor
      key={`${entry.editorId ?? path}:${entry.loadNonce}`}
      path={path}
      visible={visible}
      content={entry.content}
      viewMode={mode}
      onViewModeChange={changeViewMode}
      wordWrap={wordWrap}
      onToggleWordWrap={() => setWordWrap((wrap) => !wrap)}
    />
  );
}

function FileLoadError({ path, entry }: { path: string; entry: OpenFileState }) {
  const { t } = useTranslation();
  const reloadFile = useFilesStore((s) => s.reloadFile);
  const openSessionFileExternally = useFilesStore((s) => s.openSessionFileExternally);
  const launch = useFilesStore((s) => s.externalEditorLaunches[path]);
  const opening = launch?.status === "opening";
  const opened = launch?.status === "opened";
  const openError = launch?.status === "error" ? launch.error : null;

  // Native read commands return strings; all document-size guards name the
  // same limit, including compressed, database and remote read paths.
  const tooLarge = entry.session !== undefined && /\bexceeds\b[^\n]*\b64 MiB\b/.test(entry.error ?? "");
  const invalidJsonl = entry.session !== undefined && /(?:invalid native JSONL on line|native JSONL line \d+ must be an object)/.test(entry.error ?? "");
  const externalRecovery = tooLarge || invalidJsonl;
  const unavailableReason = isWeb
    ? "files.externalEditorDesktopOnly"
    : entry.session?.remote || entry.session?.remotePath
      ? "files.externalEditorRemote"
      : ["dsh", "opencode", "agy"].includes(entry.session?.engine ?? "")
        ? "files.externalEditorStructured"
        : null;

  const openExternalEditor = async () => {
    if (opening || unavailableReason) return;
    try {
      await openSessionFileExternally(path);
    } catch {
      // The store retains the failure for this tab, including across reloads.
    }
  };

  return (
    <EmptyState className="flex-col gap-3 p-6">
      <p className={tooLarge ? "text-body-medium text-text-primary" : "text-body-medium text-text-error-primary"}>
        {t(tooLarge ? "files.sessionFileTooLargeTitle" : "files.fileNotFound")}
      </p>
      <p className="max-w-md break-all text-caption-1-regular text-text-tertiary">
        {tooLarge ? t("files.sessionFileTooLarge") : entry.error}
      </p>
      {externalRecovery && unavailableReason && (
        <p className="max-w-md text-caption-1-regular text-text-tertiary">{t(unavailableReason)}</p>
      )}
      {externalRecovery && entry.sourcePath && (
        <p className="max-w-md break-all text-caption-1-regular text-text-tertiary">{entry.sourcePath}</p>
      )}
      <div className="flex flex-wrap justify-center gap-2">
        {externalRecovery && !unavailableReason && (
          <Button
            variant="secondary"
            size="small"
            leadingIcon={ExternalLink}
            aria-label={t("files.openInDefaultEditor")}
            aria-busy={opening}
            disabled={opening}
            onClick={() => void openExternalEditor()}
          >
            {t(opening ? "files.externalEditorOpening" : "files.openInDefaultEditor")}
          </Button>
        )}
        <Button variant="secondary" size="small" onClick={() => void reloadFile(path)}>
          {t("common.refresh")}
        </Button>
      </div>
      {openError && (
        <p role="alert" className="max-w-md break-all text-caption-1-regular text-text-error-primary">
          {t("files.externalEditorFailed", { error: openError })}
        </p>
      )}
      {opened && (
        <p role="status" className="max-w-md text-caption-1-regular text-text-tertiary">{t("files.externalEditorOpened")}</p>
      )}
    </EmptyState>
  );
}

interface FileEditorProps {
  path: string;
  visible: boolean;
  content: FileContent;
  viewMode: EditorViewMode;
  onViewModeChange: (mode: EditorViewMode) => void;
  wordWrap: boolean;
  onToggleWordWrap: () => void;
}

function useEditorRef() {
  const editorRef = useRef<EditorView | null>(null);
  useEffect(() => {
    const measure = () => {
      const view = editorRef.current;
      if (view?.dom.isConnected) view.requestMeasure();
    };
    window.addEventListener(FONT_CHANGE_EVENT, measure);
    window.addEventListener(TYPOGRAPHY_CHANGE_EVENT, measure);
    return () => {
      window.removeEventListener(FONT_CHANGE_EVENT, measure);
      window.removeEventListener(TYPOGRAPHY_CHANGE_EVENT, measure);
      editorRef.current = null;
    };
  }, []);
  return editorRef;
}

function useEditorExtensions(name: string, wordWrap: boolean, searchExtensions: Extension[], symbols: boolean) {
  const [langExt, setLangExt] = useState<Extension[]>([]);
  // Resolve a CodeMirror grammar from the file extension (lazy-loaded).
  useEffect(() => {
    let cancelled = false;
    setLangExt([]);
    const desc = LanguageDescription.matchFilename(languages, name);
    if (!desc) return;
    void desc.load().then((ext) => {
      if (!cancelled) setLangExt([ext]);
    });
    return () => {
      cancelled = true;
    };
  }, [name]);

  return useMemo(
    () => [
      CM_LINE_SELECTION,
      ...langExt,
      ...searchExtensions,
      ...(symbols ? [symbolLinks] : []),
      ...(wordWrap ? [EditorView.lineWrapping] : []),
    ],
    [langExt, wordWrap, searchExtensions, symbols],
  );
}

function useLineLocation(
  { path, viewMode, onViewModeChange }: FileEditorProps,
  editorView: EditorView | null,
  isActiveTab: boolean,
) {
  const lineLocation = useFilesStore((s) => s.lineLocation?.path === path ? s.lineLocation : null);

  useEffect(() => {
    if (!isActiveTab || !lineLocation) return;
    if (viewMode !== "edit") {
      onViewModeChange("edit");
      return;
    }
    if (!editorView?.dom.isConnected) return;
    const { doc } = editorView.state;
    const first = doc.line(Math.min(lineLocation.from, doc.lines));
    const last = doc.line(Math.min(lineLocation.to, doc.lines));
    if (lineLocation.symbol) {
      const { name, column } = lineLocation.symbol;
      // The target could have changed on disk since the lookup. Never
      // highlight unrelated characters at the old offset.
      const start = first.from + Math.min(column, first.length);
      const found = first.number === lineLocation.from && first.text.startsWith(name, column);
      const range = EditorSelection.range(start, found ? start + name.length : start);
      editorView.dispatch({
        selection: range,
        effects: EditorView.scrollIntoView(range, { y: "center" }),
      });
      if (useFilesStore.getState().fileSplit?.focus !== "chat") editorView.focus();
    } else {
      editorView.dispatch({
        selection: { anchor: first.from, head: last.to },
        scrollIntoView: true,
      });
    }
    useFilesStore.setState((s) => s.lineLocation === lineLocation ? { lineLocation: null } : s);
  }, [editorView, isActiveTab, lineLocation, onViewModeChange, viewMode]);
}

function useQuoteSelection(
  { path, viewMode }: FileEditorProps,
  editorRef: RefObject<EditorView | null>,
  isSession: boolean,
) {
  const { t } = useTranslation();
  const [hasSelection, setHasSelection] = useState(false);
  const updateSelection = useCallback((update: ViewUpdate) => {
    if (update.startState.selection.main.empty !== update.state.selection.main.empty) {
      setHasSelection(!update.state.selection.main.empty);
    }
  }, []);
  const activeWorkspace = useChatStore((s) => s.active?.workspacePath);
  const referencePath = activeWorkspace ? workspaceRelativePrefix(activeWorkspace, path) : null;
  // Transcripts and names the reference syntax cannot carry get no entry;
  // other unmet preconditions stay visible with the reason (ui-ux-spec §3).
  const showQuote = viewMode === "edit" && !isSession &&
    (referencePath === null || isTextReferencePath(referencePath));
  const quoteBlockedReason = !activeWorkspace
    ? t("files.quoteSelectionNoSession")
    : referencePath === null
      ? t("files.quoteSelectionOutsideWorkspace")
      : hasSelection ? undefined : t("files.quoteSelectionEmpty");

  const quoteSelection = () => {
    const { active, drafts, setDraft } = useChatStore.getState();
    const view = editorRef.current;
    if (!active || !view || isSession) return;
    const relativePath = workspaceRelativePrefix(active.workspacePath, path);
    if (!relativePath) return;
    const reference = formatTextReference(relativePath, view.state);
    if (!reference) return;
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const previous = drafts[key] ?? "";
    setDraft(key, previous ? `${previous}\n\n${reference}\n\n` : `${reference}\n\n`);
    // A full-width file gives way to the composer. A split keeps its selection in view.
    dismissCenterSurfaces("keepSplit");
    focusComposerWhenVisible(composerBridgeRef);
  };
  return {
    setHasSelection,
    updateSelection,
    onQuoteSelection: showQuote ? quoteSelection : undefined,
    quoteBlockedReason,
  };
}

function useFilePreview(
  { path, onViewModeChange }: FileEditorProps,
  draft: string,
  isActiveTab: boolean,
  { closeEditorSearch, dismissEditorSearch }: ReturnType<typeof useEditorSearch>,
) {
  // HTML preview reload: bumped to remount the iframe (the frame reads the
  // saved file itself, so there is nothing else to refresh).
  const [previewReloadKey, setPreviewReloadKey] = useState(0);
  // Find bar for the markdown preview (⌘F / header button); closing the
  // preview drops it so switching back to read mode starts clean.
  const [previewSearchOpen, setPreviewSearchOpen] = useState(false);
  // Keep the offset across preview remounts, but not edits or file reloads.
  const setPreviewScrollNode = usePreviewScrollMemory(path, isActiveTab, previewSearchOpen);
  useEffect(() => {
    forgetPreviewScroll(path);
  }, [path, draft]);
  // The find card belongs to the active editor. Close it when another tab
  // becomes active, before the old SurfaceItem turns invisible: its expanded
  // replace row is a Collapsible, and content kept mounted there used to stay
  // painted over the newly active file.
  useLayoutEffect(() => {
    if (isActiveTab) return;
    dismissEditorSearch();
    // The preview find bar belongs to this tab too; do not bring it back
    // when the tab is activated again.
    setPreviewSearchOpen(false);
  }, [isActiveTab, dismissEditorSearch]);

  const handleViewModeChange = useCallback((mode: EditorViewMode) => {
    setPreviewSearchOpen(false);
    // Close before the CodeMirror view unmounts, otherwise the open-panel
    // state and match highlights would be dropped without a teardown.
    closeEditorSearch();
    onViewModeChange(mode);
  }, [closeEditorSearch, onViewModeChange]);

  // 刷新走 §4.1 转圈 → 对号：iframe 重挂载没有可等待的完成事件，对号 = 重新
  // 加载指令已下发（与内置浏览器的刷新语义一致）。
  const reloadPreview = useActionFeedback({ spin: true });
  const handleReloadPreview = () => {
    void reloadPreview.start(() => {
      setPreviewReloadKey((key) => key + 1);
      return Promise.resolve();
    });
  };

  return {
    previewReloadKey,
    previewSearchOpen,
    setPreviewSearchOpen,
    setPreviewScrollNode,
    headerProps: {
      onViewModeChange: handleViewModeChange,
      reloadFeedback: reloadPreview.feedback,
      onReloadPreview: handleReloadPreview,
      searchOpen: previewSearchOpen,
      onToggleSearch: () => setPreviewSearchOpen((open) => !open),
    },
  };
}

function FilePreview({ path, content, name, draft, isActiveTab, focused, preview }: {
  path: string;
  content: FileContent;
  name: string;
  draft: string;
  isActiveTab: boolean;
  focused: boolean;
  preview: ReturnType<typeof useFilePreview>;
}) {
  const { previewReloadKey, previewSearchOpen, setPreviewSearchOpen, setPreviewScrollNode } = preview;
  return isMarkdownFile(name) ? (
    <MarkdownPreview
      path={path}
      draft={draft}
      // The source belongs to the body on screen, not to the path: the
      // remote reader that served it may already be gone.
      remote={content.readOnly === true}
      active={isActiveTab}
      searchOpen={previewSearchOpen}
      onSearchOpenChange={setPreviewSearchOpen}
      bindSearchShortcut={focused}
      onScrollNode={setPreviewScrollNode}
    />
  ) : (
    <HtmlPreview
      path={path}
      name={name}
      reloadKey={previewReloadKey}
      active={isActiveTab}
    />
  );
}

function useEditorSurface(
  props: FileEditorProps,
  name: string,
  isActiveTab: boolean,
  isSession: boolean,
  { draft, setDraft, readOnly, saving }: ReturnType<typeof useEditorDraft>,
) {
  const dark = useIsDark();
  const editorRef = useEditorRef();
  // Editor find/replace: React owns the visible card, CodeMirror owns the
  // search state, match highlighting and navigation commands. The native
  // panel is replaced by a hidden element (see editor-search.ts).
  const [editorView, setEditorView] = useState<EditorView | null>(null);
  const quote = useQuoteSelection(props, editorRef, isSession);
  useLineLocation(props, editorView, isActiveTab);
  const search = useEditorSearch(editorRef, readOnly);
  const symbols = !isSession && !readOnly && props.content.kind === "text" && !!sourceExtensions(name);
  const extensions = useEditorExtensions(name, props.wordWrap, search.searchExtensions, symbols);
  const preview = useFilePreview(props, draft, isActiveTab, search);

  return {
    preview,
    symbols,
    editorView,
    onQuoteSelection: quote.onQuoteSelection,
    quoteBlockedReason: quote.quoteBlockedReason,
    editorProps: {
      value: draft,
      onCreateEditor(view: EditorView) {
        editorRef.current = view;
        setEditorView(view);
        quote.setHasSelection(!view.state.selection.main.empty);
      },
      onUpdate: quote.updateSelection,
      onChange: setDraft,
      extensions,
      theme: dark ? "dark" as const : "light" as const,
      readOnly: readOnly || (isSession && saving),
      basicSetup: CM_BASIC_SETUP,
    },
    panelProps: {
      view: editorView,
      ...search.panelProps,
      readOnly,
      isMac: IS_MAC,
      documentText: draft,
    },
  };
}

function FileEditor(props: FileEditorProps) {
  const { path, content, viewMode, wordWrap, onToggleWordWrap } = props;
  const reloadFile = useFilesStore((s) => s.reloadFile);
  const entry = useFilesStore((s) => s.fileStates[path]);
  // Keep the visible file mounted when focus moves to the chat. Only
  // the focused side owns window-level shortcuts such as Cmd/Ctrl+S.
  const isActiveTab = useFilesStore((s) => props.visible && s.activeFilePath === path);
  const focused = useFilesStore((s) => isActiveTab && s.fileSplit?.focus !== "chat");
  const name = entry?.name ?? fileName(path);
  const isMarkdown = isMarkdownFile(name);
  const isHtml = isHtmlFile(name);
  // HTML gets the preview toggle only where the preview protocol exists
  // (desktop), and opens as code: rendering runs the page's scripts, so it
  // waits for an explicit click (see editor-view-mode.ts).
  const canPreview = canPreviewFile(name, !isWeb);

  const state = useEditorDraft(path, content, focused);
  const { draft, dirty, readOnly, save, saving, saveError } = state;
  const surface = useEditorSurface(props, name, isActiveTab, Boolean(entry?.session), state);
  const { preview, editorView } = surface;

  if (content.kind === "image") {
    return <ImageFileView name={name} dataUrl={content.dataUrl} />;
  }

  if (content.kind === "binary") {
    return <BinaryFileView name={name} />;
  }

  return (
    // Inactive SurfaceItems lose display:flex. Keep the Markdown scroll box
    // bounded by the tab's height even when flex-1 no longer applies.
    <div className={cx("@container/editor flex min-h-0 min-w-0 flex-1 flex-col", isMarkdown && viewMode === "preview" && "h-full")}>
      <FileEditorHeader
        path={entry?.sourcePath ?? path}
        name={name}
        encoding={content.encoding ?? "utf-8"}
        decodeError={content.decodeError === true}
        truncated={content.truncated}
        encodingChangeDisabled={dirty || content.readOnly === true || content.truncated || Boolean(entry?.session)}
        onEncodingChange={(encoding) => void reloadFile(path, encoding)}
        dirty={dirty}
        readOnly={readOnly}
        canPreview={canPreview}
        isMarkdown={isMarkdown}
        isHtml={isHtml}
        viewMode={viewMode}
        {...preview.headerProps}
        saving={saving}
        onSave={save}
        wordWrap={wordWrap}
        onToggleWordWrap={onToggleWordWrap}
        onQuoteSelection={surface.onQuoteSelection}
        quoteBlockedReason={surface.quoteBlockedReason}
      />
      {saveError && (
        <p className="shrink-0 break-all border-b border-border-button-default px-3 py-1.5 text-caption-1-regular text-text-error-primary">
          {saveError}
        </p>
      )}
      {canPreview && viewMode === "preview" ? (
        <FilePreview
          path={path}
          content={content}
          name={name}
          draft={draft}
          isActiveTab={isActiveTab}
          focused={focused}
          preview={preview}
        />
      ) : (
        <div className="relative flex min-h-0 min-w-0 flex-1">
          <CodeMirror
            className="min-h-0 flex-1 overflow-hidden [&_.cm-editor]:h-full"
            height="100%"
            {...surface.editorProps}
          />
          <EditorSearchPanel {...surface.panelProps} />
          {surface.symbols && editorView && (
            <SymbolNavigation view={editorView} path={path} draft={draft}
              active={isActiveTab && !surface.panelProps.open} />
          )}
        </div>
      )}
    </div>
  );
}

export default EditorPane;

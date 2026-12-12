import {
  memo,
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import {
  Streamdown,
  defaultRehypePlugins,
  type Components,
  type StreamdownTranslations,
} from "streamdown";
import type {
  ImgHTMLAttributes,
  AnchorHTMLAttributes,
  ComponentProps,
} from "react";
import { code } from "@streamdown/code";
import { math } from "@streamdown/math";
import { mermaid } from "@streamdown/mermaid";
import { cjk } from "@streamdown/cjk";
import "katex/dist/katex.min.css";
import { registerShortcutHandler } from "@/features/shortcuts/runtime";
import { FindOnlyPanel } from "@/components/base/find-panel/find-only-panel";
import { useFilesStore } from "@/features/files/store";
import { openExternal } from "@/lib/platform";
import { markdownImageRehypePlugin, normalizePathSegments } from "./markdown-image-src";
import {
  clearMarkdownSearchHighlights,
  findMarkdownMatches,
  paintMarkdownSearchHighlights,
  scrollRangeIntoView,
} from "./markdown-search";

// Plugins are stateless singletons; a module-level reference keeps the
// Streamdown `plugins` prop stable across renders.
const PLUGINS = { code, math, mermaid, cjk };
// External links are handed to the OS browser by the `a` override below;
// Streamdown's link-safety modal would be a second, redundant gate.
const LINK_SAFETY = { enabled: false };

/** 预览正文内的链接样式（index.css 的 .md-preview-link）：沿用聊天
 *  Markdown 的绿色点状下划线，深浅色随语义 token 翻转。Streamdown 只在
 *  自己的 link 组件上写类名，组件被替换后会丢——这里显式带上。 */
const LINK_CLASS = "md-preview-link";

type StreamdownRehypePlugins = NonNullable<
  ComponentProps<typeof Streamdown>["rehypePlugins"]
>;

/** Streamdown 默认 rehype 链里的 sanitize 条目（`[plugin, schema]`）。只克隆
 *  它的 schema、在 `protocols.src` 上补 `asset`，其余（clobberPrefix、href
 *  协议、tel/streamdown）沿用上游，不另行复刻。 */
function streamdownSanitizeEntry(): [unknown, { protocols?: Record<string, string[]> }] {
  return defaultRehypePlugins.sanitize as unknown as [
    unknown,
    { protocols?: Record<string, string[]> },
  ];
}

/**
 * 预览自己的 rehype 链：raw → 图片解析 → sanitize。
 *
 * 不能用 Streamdown 的默认链：它末尾的 `rehype-harden`（空 defaultOrigin +
 * 通配前缀）会在 `img` 组件覆写之前把 `./pic.png` 归一成盘根 `/pic.png`、
 * 把裸相对/绝对路径的 src 整个换成 "[Image blocked: …]" 文本，本地图片因此
 * 永远不显示（#1502）。harden 的通配配置实质只做协议过滤和相对路径归一，
 * 协议过滤由 sanitize 负责，链接/图片 scheme 则由下面两个组件覆写把关。
 *
 * 图片目录以插件**选项**传入（`[markdownImageRehypePlugin, { sourceFilePath }]`）：
 * Streamdown 2.6 按「插件函数名 + 序列化选项」缓存解析器，闭包形式的工厂给
 * 每份文档算出同一个 key，第二份文档于是用第一份的目录解析相对路径。
 */
function previewRehypePlugins(path: string): StreamdownRehypePlugins {
  const [sanitize, schema] = streamdownSanitizeEntry();
  const protocols = schema.protocols ?? {};
  return [
    defaultRehypePlugins.raw,
    [markdownImageRehypePlugin, { sourceFilePath: path }],
    [sanitize, { ...schema, protocols: { ...protocols, src: [...(protocols.src ?? []), "asset", "ccgui-asset"] } }],
  ] as StreamdownRehypePlugins;
}

/** Relative link target (`./docs/x.md`, `../a.png`) → absolute path next to
 *  the markdown file; null when the href is a URL / scheme / anchor / a
 *  directory, none of which may be handed to the file editor. */
function resolveMarkdownLinkPath(
  href: string,
  sourceFilePath: string,
): string | null {
  let cleaned: string;
  try {
    cleaned = decodeURIComponent(href);
  } catch {
    cleaned = href;
  }
  if (!cleaned || cleaned.startsWith("#")) return null;
  // Any scheme (http:, https:, mailto:, file:, data:, …) stays out of the
  // file-open path; http(s)/mailto are handled before this call.
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(cleaned)) return null;
  const pathOnly = cleaned.replace(/[?#].*$/, "");
  if (!pathOnly) return null;
  // Directory links (`./docs/`) and extension-less segments are not files.
  const lastSegment = pathOnly.split(/[\\/]/).filter(Boolean).pop() ?? "";
  if (!lastSegment.includes(".")) return null;
  if (/^([a-zA-Z]:[\\/]|\/|\\\\)/.test(pathOnly)) {
    return normalizePathSegments(pathOnly);
  }
  const sepIdx = Math.max(
    sourceFilePath.lastIndexOf("/"),
    sourceFilePath.lastIndexOf("\\"),
  );
  if (sepIdx <= 0) return null;
  try {
    return normalizePathSegments(`${sourceFilePath.slice(0, sepIdx)}/${pathOnly}`);
  } catch {
    return null;
  }
}

/** The parsed document, isolated behind memo: opening/closing the find bar or
 *  typing in it must not re-parse the markdown. */
const MarkdownDocument = memo(function MarkdownDocument({
  draft,
  components,
  translations,
  rehypePlugins,
}: {
  draft: string;
  components: Components;
  translations: Partial<StreamdownTranslations>;
  rehypePlugins: StreamdownRehypePlugins;
}) {
  return (
    <Streamdown
      mode="static"
      plugins={PLUGINS}
      components={components}
      rehypePlugins={rehypePlugins}
      translations={translations}
      linkSafety={LINK_SAFETY}
    >
      {draft}
    </Streamdown>
  );
});

export function MarkdownPreview({
  path,
  draft,
  active = true,
  searchOpen = false,
  onSearchOpenChange,
  bindSearchShortcut = false,
  onScrollNode,
}: {
  path: string;
  draft: string;
  /** Whether this preview is the visible surface. Kept so find highlights
   *  repaint when the tab comes back into view; standalone callers default
   *  to true. */
  active?: boolean;
  /** Controlled find-bar visibility. Omit (dialogs) for a preview without
   *  search affordances. */
  searchOpen?: boolean;
  onSearchOpenChange?: (open: boolean) => void;
  /** Register the shared ⌘F shortcut while this preview is the visible file
   *  tab. Dialogs leave it off so they don't steal the key. */
  bindSearchShortcut?: boolean;
  /** Receives the scroll container so the files layer can remember offsets;
   *  dialogs omit it. */
  onScrollNode?: (node: HTMLDivElement | null) => void;
}) {
  const { t } = useTranslation();
  // Preview parses a deferred copy of the draft: re-parsing the whole
  // document per keystroke would jank typing.
  const deferredDraft = useDeferredValue(draft);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const contentRef = useRef<HTMLDivElement | null>(null);
  const setScrollNode = useCallback((node: HTMLDivElement | null) => {
    scrollRef.current = node;
    onScrollNode?.(node);
  }, [onScrollNode]);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const [query, setQuery] = useState("");
  const [cursor, setCursor] = useState(0);
  const [matchCount, setMatchCount] = useState(0);
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [wholeWord, setWholeWord] = useState(false);
  const [useRegex, setUseRegex] = useState(false);
  const rangesRef = useRef<Range[]>([]);
  // Highlights live in a global registry: only clear them when this preview
  // actually painted, so a hidden/new preview can't wipe a sibling's search.
  const paintedRef = useRef(false);

  const components = useMemo<Components>(
    () => ({
      // srcs are already resolved to loadable URLs by the rehype plugin above;
      // re-running the resolver here would decode those URLs a second time.
      img: (props: ImgHTMLAttributes<HTMLImageElement>) => (
        <img {...props} className="max-w-full" />
      ),
      a: ({
        node: _node,
        className: _className,
        href,
        children,
        ...rest
      }: AnchorHTMLAttributes<HTMLAnchorElement> & { node?: unknown }) => {
        const url = href ?? "";
        if (/^https?:/i.test(url) || /^mailto:/i.test(url)) {
          return (
            <a
              {...rest}
              className={LINK_CLASS}
              href={url}
              onClick={(event) => {
                event.preventDefault();
                event.stopPropagation();
                openExternal(url);
              }}
            >
              {children}
            </a>
          );
        }
        // Relative/absolute file targets open as editor tabs (resolved next
        // to the markdown file). Letting the webview navigate instead would
        // replace the app shell.
        const localPath = resolveMarkdownLinkPath(url, path);
        if (localPath) {
          return (
            <a
              {...rest}
              className={LINK_CLASS}
              href={url}
              title={localPath}
              onClick={(event) => {
                event.preventDefault();
                event.stopPropagation();
                void useFilesStore.getState().openFile(localPath);
              }}
            >
              {children}
            </a>
          );
        }
        // In-page anchors and unrecognized schemes stay inert text — same
        // policy as chat markdown (a "#" href would hit HashRouter).
        return <span>{children}</span>;
      },
    }),
    [path],
  );
  // Stable per file: Streamdown keys its parse cache on plugin identity, and a
  // fresh resolver closure per render would throw that cache away.
  const rehypePlugins = useMemo(() => previewRehypePlugins(path), [path]);
  const translations = useMemo<Partial<StreamdownTranslations>>(
    () => ({
      close: t("files.markdown.close"),
      copied: t("files.markdown.copied"),
      copyCode: t("files.markdown.copyCode"),
      copyTable: t("files.markdown.copyTable"),
      copyTableAsCsv: t("files.markdown.copyTableAsCsv"),
      copyTableAsMarkdown: t("files.markdown.copyTableAsMarkdown"),
      copyTableAsTsv: t("files.markdown.copyTableAsTsv"),
      downloadDiagram: t("files.markdown.downloadDiagram"),
      downloadDiagramAsMmd: t("files.markdown.downloadDiagramAsMmd"),
      downloadDiagramAsPng: t("files.markdown.downloadDiagramAsPng"),
      downloadDiagramAsSvg: t("files.markdown.downloadDiagramAsSvg"),
      downloadFile: t("files.markdown.downloadFile"),
      downloadImage: t("files.markdown.downloadImage"),
      downloadTable: t("files.markdown.downloadTable"),
      downloadTableAsCsv: t("files.markdown.downloadTableAsCsv"),
      downloadTableAsMarkdown: t("files.markdown.downloadTableAsMarkdown"),
      exitFullscreen: t("files.markdown.exitFullscreen"),
      imageNotAvailable: t("files.markdown.imageNotAvailable"),
      resetView: t("files.markdown.resetView"),
      viewFullscreen: t("files.markdown.viewFullscreen"),
      zoomIn: t("files.markdown.zoomIn"),
      zoomOut: t("files.markdown.zoomOut"),
    }),
    [t],
  );

  // ⌘F toggles the find bar (the shared "chatSearch" action is the one
  // content-search binding). Only the visible file tab registers, so the key
  // never opens a search bar on an invisible preview.
  const searchOpenRef = useRef(searchOpen);
  useEffect(() => {
    searchOpenRef.current = searchOpen;
  }, [searchOpen]);
  useEffect(() => {
    if (!bindSearchShortcut || !onSearchOpenChange) return;
    return registerShortcutHandler("chatSearch", () => {
      onSearchOpenChange(!searchOpenRef.current);
    });
  }, [bindSearchShortcut, onSearchOpenChange]);
  useEffect(() => {
    if (!searchOpen) return;
    const raf = requestAnimationFrame(() => {
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    });
    return () => cancelAnimationFrame(raf);
  }, [searchOpen]);

  // Recompute matches on query/content/cursor changes; the MutationObserver
  // picks up content Streamdown renders late (mermaid diagrams, lazy nodes)
  // so those join the match set too. rAF coalesces bursts.
  useEffect(() => {
    const root = contentRef.current;
    if (!searchOpen || !active || !root || !query.trim()) {
      rangesRef.current = [];
      setMatchCount(0);
      if (paintedRef.current) {
        paintedRef.current = false;
        clearMarkdownSearchHighlights();
      }
      return;
    }
    let raf = 0;
    const refresh = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        const ranges = findMarkdownMatches(root, query, {
          caseSensitive,
          wholeWord,
          regexp: useRegex,
        });
        rangesRef.current = ranges;
        setMatchCount(ranges.length);
        const index = ranges.length > 0 ? Math.min(cursor, ranges.length - 1) : 0;
        paintMarkdownSearchHighlights(ranges, index);
        paintedRef.current = true;
        scrollRangeIntoView(scrollRef.current, ranges[index]);
      });
    };
    refresh();
    const observer = new MutationObserver(refresh);
    observer.observe(root, { childList: true, subtree: true, characterData: true });
    return () => {
      cancelAnimationFrame(raf);
      observer.disconnect();
    };
  }, [searchOpen, active, query, cursor, caseSensitive, wholeWord, useRegex, deferredDraft]);
  // Drop this preview's highlights on unmount.
  useEffect(
    () => () => {
      if (!paintedRef.current) return;
      paintedRef.current = false;
      clearMarkdownSearchHighlights();
    },
    [],
  );

  const safeCursor = matchCount > 0 ? Math.min(cursor, matchCount - 1) : 0;
  const handleQueryChange = (value: string) => {
    setQuery(value);
    setCursor(0);
  };
  const handleCaseSensitiveChange = (value: boolean) => {
    setCaseSensitive(value);
    setCursor(0);
  };
  const handleWholeWordChange = (value: boolean) => {
    setWholeWord(value);
    setCursor(0);
  };
  const handleRegexChange = (value: boolean) => {
    setUseRegex(value);
    setCursor(0);
  };
  const gotoNextMatch = () => {
    if (matchCount > 0) setCursor((safeCursor + 1) % matchCount);
  };
  const gotoPrevMatch = () => {
    if (matchCount > 0) setCursor((safeCursor - 1 + matchCount) % matchCount);
  };

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {searchOpen && (
        <FindOnlyPanel
          inputRef={searchInputRef}
          placeholder={t("files.markdown.searchPlaceholder")}
          query={query}
          onQueryChange={handleQueryChange}
          caseSensitive={caseSensitive}
          onCaseSensitiveChange={handleCaseSensitiveChange}
          wholeWord={wholeWord}
          onWholeWordChange={handleWholeWordChange}
          useRegex={useRegex}
          onUseRegexChange={handleRegexChange}
          current={matchCount > 0 ? safeCursor + 1 : 0}
          total={matchCount}
          onPrev={gotoPrevMatch}
          onNext={gotoNextMatch}
          onClose={() => onSearchOpenChange?.(false)}
        />
      )}
      <div
        ref={setScrollNode}
        data-markdown-preview-scroll=""
        className="min-h-0 flex-1 overflow-auto p-4 text-body-medium text-text-primary"
      >
        <div ref={contentRef}>
          <MarkdownDocument
            draft={deferredDraft}
            components={components}
            translations={translations}
            rehypePlugins={rehypePlugins}
          />
        </div>
      </div>
    </div>
  );
}

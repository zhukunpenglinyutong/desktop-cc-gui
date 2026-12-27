import {
  isValidElement,
  memo,
  startTransition,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
} from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import rehypeKatex from "rehype-katex";
import "katex/dist/katex.min.css";
import { remarkDisplayMath } from "./remark-display-math";
import { isAlertClassName, remarkGithubAlerts } from "./remark-github-alerts";
import { AlertTitle } from "./github-alerts";
import {
  prepareMathText,
  restoreMathDollars,
} from "./math-delimiters";
import { RevealText } from "./reveal-text";
import { useLiveReveal } from "./use-live-reveal";
import { useTimelineVisible } from "./timeline-visibility";
import { planLiveMarkdown, type LiveMarkdown } from "./live-markdown";
import { codeTokens, createCachedHighlighter, fenceTokens, sharedCachedHighlighter } from "./cached-highlight";
import { readLongFence } from "./long-fence";
import { splitMarkdown } from "./markdown-chunks";
import { isWeb, openExternal } from "@/lib/platform";
import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { fileName } from "@/features/files/store";
import { resolveChatFileLink } from "@/features/chat/file-link-resolution";
import FileText from "lucide-react/dist/esm/icons/file-text";
import FolderOpen from "lucide-react/dist/esm/icons/folder-open";
import { useTranslation } from "react-i18next";
import Copy from "lucide-react/dist/esm/icons/copy";
import Check from "lucide-react/dist/esm/icons/check";
import { useCopied } from "@/hooks/use-copied";
import { useLiveMarkdownText } from "@/hooks/use-throttled";
import { markdownRegistry, useRegistry } from "@ccgui/plugin-sdk";
import { FileLinkContextMenu } from "./FileLinkContextMenu";
import {
  imageCacheKey,
  isDirectImageSource,
  loadMarkdownImage,
  markdownImageCache,
} from "./markdown-image-source";
import { transformMarkdownUrl } from "./markdown-url";
import { chatPdfAttachments, localPdfPath } from "./markdown-pdf";
import { openChatFilePath } from "@/features/chat/open-chat-file";
import {
  decodeFileLink,
  isFileLinkUrl,
  isLinkableFilePath,
  resolveFilePath,
  toFileLink,
} from "@/lib/fileLinks";

const REMARK_PLUGINS = [remarkGfm, remarkMath, remarkDisplayMath, remarkGithubAlerts];
const MemoMarkdown = memo(ReactMarkdown);
/** ReactMarkdown's plugin-list prop type, derived here instead of importing
 * `PluggableList` from unified (a transitive dep we don't declare). */
type PluginListProp = NonNullable<
  ComponentProps<typeof ReactMarkdown>["remarkPlugins"]
>;

/** Above this size a single ReactMarkdown tree is split into independent
 *  ~8k-char chunk trees: live streaming only re-parses the growing tail chunk
 *  (earlier memoized chunks stay untouched), and settled historical replies
 *  mount their chunks progressively across frames. */
const PROGRESSIVE_MARKDOWN_FROM = 16_000;

/** Let the plain snapshot paint before the transition starts parsing. */
function afterPaint(callback: () => void): () => void {
  if (typeof requestAnimationFrame === "function") {
    const id = requestAnimationFrame(callback);
    return () => cancelAnimationFrame(id);
  }
  const id = setTimeout(callback, 0);
  return () => clearTimeout(id);
}

function openExternalUrl(url: string) {
  openExternal(url);
}

function MarkdownImage({
  src = "",
  alt = "",
  title,
  workspacePath,
}: {
  src?: string;
  alt?: string;
  title?: string;
  workspacePath: string;
}) {
  // Strip URL suffixes before decoding (%23 is part of the filename).
  const direct = isDirectImageSource(src);
  const source = direct ? src : src.replace(/[?#].*$/, "");
  const key = imageCacheKey(source, workspacePath);
  // Keyed by source so a changed src never shows the previous image.
  const [loaded, setLoaded] = useState<{ key: string; url: string | null } | null>(null);

  useEffect(() => {
    if (!source || direct) return;
    let cancelled = false;
    void loadMarkdownImage(source, workspacePath).then((image) => {
      if (!cancelled) setLoaded({ key, url: image?.dataUrl ?? null });
    });
    return () => {
      cancelled = true;
    };
  }, [source, workspacePath, direct, key]);

  // A remount (virtualizer scroll back) paints the cached copy at once while
  // the effect checks the file is unchanged.
  const imageUrl = direct
    ? source
    : loaded?.key === key
      ? loaded.url
      : markdownImageCache.peek(key)?.dataUrl ?? null;
  const [failed, setFailed] = useState<string | null>(null);
  if (!imageUrl || failed === imageUrl) {
    return alt ? <span className="md-image-fallback">{alt}</span> : null;
  }
  return (
    <img
      src={imageUrl}
      alt={alt}
      title={title}
      className="md-image"
      loading="lazy"
      onError={() => setFailed(imageUrl)}
    />
  );
}

/** Green dotted-underline file link (parity with desktop-cc-gui). */
function FileLink({
  href,
  path,
  workspacePath,
  children,
}: {
  href: string;
  path: string;
  workspacePath: string;
  children: ReactNode;
}) {
  const resolved = resolveFilePath(path, workspacePath);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  return (
    <>
      <a
        className="md-file-link"
        href={href}
        title={resolved ?? path}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          openChatFilePath(path, workspacePath);
        }}
        onContextMenu={(event) => {
          event.preventDefault();
          event.stopPropagation();
          setMenu({ x: event.clientX, y: event.clientY });
        }}
      >
        {children}
      </a>
      {menu && (
        <FileLinkContextMenu
          menu={{ ...menu, path, resolvedPath: resolved, workspacePath }}
          onClose={() => setMenu(null)}
        />
      )}
    </>
  );
}

/** A PDF is binary in the editor. Keep the usual file link and context
 * menu, plus a direct way to locate it without launching an external app. */
function PdfAttachment({ path, workspacePath, children }: {
  path: string;
  workspacePath: string;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const [error, setError] = useState("");
  const resolved = resolveFilePath(path, workspacePath);
  const name = fileName(resolved ?? path);
  const label = extractText(children).trim();
  async function reveal() {
    setError("");
    try {
      const target = await resolveChatFileLink(path, workspacePath);
      if (target) await ipc.revealInFileManager(target);
    } catch (e) {
      setError(errorText(e));
    }
  }
  return (
    <span className="md-pdf">
      <FileText className="size-5 shrink-0 text-text-secondary" aria-hidden />
      <span className="min-w-0 flex-1">
        <FileLink href={toFileLink(path)} path={path} workspacePath={workspacePath}>
          {label ? children : name}
        </FileLink>
        {label && label !== name && <span className="block text-caption-1-regular text-text-secondary">{name}</span>}
        {error && <span role="alert" className="block">{t("files.opFailed", { message: error })}</span>}
      </span>
      {!isWeb && resolved && (
        <button
          type="button"
          onClick={reveal}
          className="shrink-0 cursor-pointer rounded-md p-2 hover:bg-background-tertiary-hover"
          aria-label={t("files.revealInFileManager")}
          title={t("files.revealInFileManager")}
        >
          <FolderOpen className="size-4" aria-hidden />
        </button>
      )}
    </span>
  );
}

type RenderOptions = {
  remarkPlugins: PluginListProp;
  rehypePlugins: PluginListProp;
  components: Components;
};

// Keep the original DOM hierarchy and skip parsing unchanged parts.
const LivePart = memo(function LivePart({
  part,
  rehypePlugins,
  ...options
}: RenderOptions & { part: LiveMarkdown["parts"][number] }) {
  return (
    <ReactMarkdown
      {...options}
      rehypePlugins={[...rehypePlugins, part.plan.plugin]}
      urlTransform={transformMarkdownUrl}
    >
      {part.source}
    </ReactMarkdown>
  );
});

/** One independently parsed slice of a large document. Memoized so the
 *  transition that mounts later slices never re-parses earlier ones. */
const MarkdownChunk = memo(function MarkdownChunk({
  text,
  builtInOnly,
  growing,
  remarkPlugins,
  rehypePlugins,
  components,
}: RenderOptions & { text: string; builtInOnly: boolean; growing: boolean }) {
  const fence = builtInOnly && text.length > PROGRESSIVE_MARKDOWN_FROM ? readLongFence(text) : undefined;
  const direct = fence && fence.value.length >= PROGRESSIVE_MARKDOWN_FROM ? fence : undefined;
  const highlight = !growing || !!direct?.closed;
  const markdown = direct ? direct.tail : text;
  const hasTail = direct && /[^ \t\r\n]/.test(markdown);
  return (
    <div className="md-chunk">
      {direct && (
        <CodeBlock>
          <FenceCode
            language={direct.language}
            className={(highlight ? "hljs " : "") + "language-" + direct.language}
            highlight={highlight}
          >{direct.value}</FenceCode>
        </CodeBlock>
      )}
      {hasTail && "\n"}
      {(!direct || hasTail) && (
        <ReactMarkdown
          remarkPlugins={remarkPlugins}
          rehypePlugins={rehypePlugins}
          components={components}
          urlTransform={transformMarkdownUrl}
        >
          {markdown}
        </ReactMarkdown>
      )}
    </div>
  );
});

// Only the built-in highlighter's validated text/span tree reaches here.
// Keep escaping in React, and memoize by the existing bounded cache entry.
type Tokens = NonNullable<ReturnType<typeof codeTokens>>;
function renderTokens(tokens: Tokens): ReactNode {
  return tokens.map((token, i) => token.type === "text" ? token.value : (
    <span key={i} className={token.properties.className.join(" ")}>{renderTokens(token.children)}</span>
  ));
}
const HighlightedTokens = memo(function HighlightedTokens({ tokens }: { tokens: Tokens }) {
  return <>{renderTokens(tokens)}</>;
});

const TOKENS_PER_GROUP = 512;
const GROUPS_PER_FRAME = 8;
const NO_GROUPS: Tokens[] = [];

// Highlight the complete source once so multiline strings and comments
// keep their grammar context. Split only at top-level text line endings.
function tokenGroups(tokens: Tokens) {
  const groups: Tokens[] = [];
  let start = 0;
  for (let i = 0; i < tokens.length - 1; i++) {
    const token = tokens[i];
    if (i - start < TOKENS_PER_GROUP || token.type !== "text" ||
        !token.value.endsWith("\n") || token.value.endsWith("\n\n")) continue;
    const group = tokens.slice(start, i);
    if (token.value.length > 1) group.push({ type: "text", value: token.value.slice(0, -1) });
    groups.push(group);
    start = i + 1;
  }
  groups.push(tokens.slice(start));
  return groups;
}

function groupText(tokens: Tokens): string {
  return tokens.map(token => token.type === "text" ? token.value : groupText(token.children)).join("");
}

const TokenGroup = memo(function TokenGroup({ tokens, active, last }: {
  tokens: Tokens; active: boolean; last: boolean;
}) {
  const text = useMemo(() => groupText(tokens), [tokens]);
  const content = active ? renderTokens(tokens) : text;
  if (last) return <>{content}</>;
  // Keep the line break outside the inline block so selection and innerText
  // contain precisely one LF at the boundary. Reserve off-screen line height.
  return (
    <>
      <span style={{
        display: "inline-block", verticalAlign: "bottom", contentVisibility: "auto",
        containIntrinsicBlockSize: `auto ${text.split("\n").length}lh`,
      }}>{content}</span>{"\n"}
    </>
  );
});

const FenceCode = memo(function FenceCode({ children, language, className, highlight }: {
  children: string; language: string; className: string; highlight: boolean;
}) {
  const groups = useMemo(() => {
    const tokens = highlight && fenceTokens(language, children);
    return tokens ? tokenGroups(tokens) : NO_GROUPS;
  }, [language, children, highlight]);
  const [progress, setProgress] = useState({ groups, count: 1 });
  if (groups !== progress.groups) setProgress({ groups, count: 1 });
  const ref = useRef<HTMLElement>(null);
  const visible = useTimelineVisible();
  const busy = progress.count < groups.length;
  useEffect(() => {
    if (!visible || !busy) return;
    function advance() {
      // Replacing selected text nodes with spans would collapse the range.
      const selection = window.getSelection();
      if (ref.current && selection?.rangeCount && !selection.isCollapsed &&
          selection.getRangeAt(0).intersectsNode(ref.current)) {
        document.addEventListener("selectionchange", advance, { once: true });
        return;
      }
      startTransition(() => setProgress({ groups, count: progress.count + GROUPS_PER_FRAME }));
    }
    const cancel = afterPaint(advance);
    return () => {
      cancel();
      document.removeEventListener("selectionchange", advance);
    };
  }, [groups, progress.count, busy, visible]);
  return (
    <code ref={ref} className={className} aria-busy={busy || undefined}>
      {groups.length === 0 ? children : groups.map((group, i) => (
        <TokenGroup key={i} tokens={group} active={i < progress.count} last={i === groups.length - 1} />
      ))}
    </code>
  );
});

/** Pull the raw text out of a rendered <code> node (hljs wraps tokens in
 * spans, so children is a tree, not a string). */
function extractText(node: ReactNode): string {
  if (node == null || typeof node === "boolean") return "";
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(extractText).join("");
  if (isValidElement(node)) return extractText(node.props.children);
  return "";
}

/** shadcn-style code block card: language header + copy button, theme-aware
 * muted surface. Single-line fences render compact with a floating copy. */
function CodeBlock({ children }: { children?: ReactNode }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();

  const codeProps = isValidElement(children) ? children.props : undefined;
  const language = /language-([\w+-]+)/.exec(codeProps?.className ?? "")?.[1] ?? null;
  const value = extractText(codeProps?.children).replace(/\n$/, "");

  const copyButton = (
    <button
      type="button"
      className="md-codeblock-copy"
      aria-label={copied ? t("common.copied") : t("chat.copy")}
      title={copied ? t("common.copied") : t("chat.copy")}
      onClick={() => copy(value)}
    >
      {copied ? <Check className="size-3.5" aria-hidden /> : <Copy className="size-3.5" aria-hidden />}
    </button>
  );

  if (!value.includes("\n")) {
    return (
      <div className="md-codeblock-single-wrap">
        <div className="md-codeblock-single-actions">{copyButton}</div>
        <pre className="md-codeblock-single">{children}</pre>
      </div>
    );
  }

  return (
    <div className="md-codeblock">
      <div className="md-codeblock-header">
        <span className="md-codeblock-language">{(language ?? "text").toUpperCase()}</span>
        {copyButton}
      </div>
      <pre>{children}</pre>
    </div>
  );
}

export default memo(function Markdown({
  text: source,
  workspacePath,
  streaming = false,
}: {
  text: string;
  workspacePath: string;
  streaming?: boolean;
}) {
  const contributions = useRegistry(markdownRegistry);
  const builtInOnly = contributions.length === 0;
  // Flush a pending parse on hide. The first visible snapshot can include
  // background appends and must reach the reveal cursor in the same commit.
  const visible = useTimelineVisible();
  const wasVisible = useRef(visible);
  const text = useLiveMarkdownText(source, streaming && visible && wasVisible.current, builtInOnly);
  // Both rehype plugins and component overrides can mutate highlighted nodes.
  const cachedHighlight = useMemo(
    () =>
      builtInOnly
        ? sharedCachedHighlighter
        : createCachedHighlighter(undefined, { entries: 0, characters: 0 }),
    [builtInOnly],
  );
  // Historical rows need no reveal spans/subscriptions. Once a live row uses
  // them, retain its DOM shape on settle so selection does not jump.
  const [revealEnabled, setRevealEnabled] = useState(streaming);
  if (streaming && !revealEnabled) setRevealEnabled(true);
  // `\[...\]` / `\(...\)` become the `$` delimiters remark-math knows, and
  // nested `$...$` inside box commands (e.g. `\colorbox{yellow}{$x$}`) must
  // not end remark-math's span early; the prepared text feeds both the plan
  // and the renderer so reveal offsets stay aligned with the DOM.
  const mathText = useMemo(() => prepareMathText(text), [text]);
  const large = text.length > PROGRESSIVE_MARKDOWN_FROM;
  // Above 16k chars, split into independent ~8k-char chunks. During live
  // streaming all chunks stay mounted as rich Markdown so the user never sees
  // formatted text collapse into raw plain text, while `MarkdownChunk` memo
  // keeps settled prefix chunks from re-parsing on each tail flush. For
  // settled historical mounts, paint plain-text placeholders first and mount
  // chunks a couple per frame so opening a huge session never blocks input.
  const chunks = useMemo(
    () => (large ? splitMarkdown(mathText) : []),
    [large, mathText],
  );
  const [markdownReadyFor, setMarkdownReadyFor] = useState<string | null>(null);
  const [visibleChunks, setVisibleChunks] = useState(0);
  useEffect(() => {
    // Returning to a kept timeline must continue from the mounted chunks.
    if (!visible || !large || streaming || revealEnabled || markdownReadyFor === mathText) return;
    let cancelled = false;
    const cancel = afterPaint(() => {
      if (cancelled) return;
      startTransition(() => {
        setVisibleChunks(1);
        setMarkdownReadyFor(mathText);
      });
    });
    return () => {
      cancelled = true;
      cancel();
    };
  }, [visible, large, streaming, revealEnabled, markdownReadyFor, mathText]);
  const showMarkdown = !large || streaming || revealEnabled || markdownReadyFor === mathText;
  const mountedChunks = streaming || revealEnabled ? chunks.length : visibleChunks;
  useEffect(() => {
    if (!visible || streaming || revealEnabled || !showMarkdown || !large || visibleChunks === 0 || visibleChunks >= chunks.length) {
      return;
    }
    let cancelled = false;
    let frame = 0;
    const schedule = (callback: () => void) => {
      if (typeof requestAnimationFrame === "function") {
        frame = requestAnimationFrame(callback);
      } else {
        frame = window.setTimeout(callback, 16);
      }
    };
    const cancel = () => {
      if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(frame);
      else window.clearTimeout(frame);
    };
    const step = () => {
      schedule(() => {
        if (cancelled) return;
        setVisibleChunks((count) => Math.min(count + 2, chunks.length));
        step();
      });
    };
    step();
    return () => {
      cancelled = true;
      cancel();
    };
  }, [visible, streaming, revealEnabled, showMarkdown, large, visibleChunks, chunks.length]);
  // Only committed snapshots can seed reuse. External plugins may transform
  // the whole document, so give them a single fresh tree every time.
  const reveal = revealEnabled && !large;
  const committed = useRef<LiveMarkdown>();
  const plan = useMemo(
    () => reveal ? planLiveMarkdown(mathText, contributions.length ? undefined : committed.current) : undefined,
    [mathText, contributions, reveal],
  );
  useLayoutEffect(() => {
    wasVisible.current = visible;
    committed.current = contributions.length ? undefined : plan;
  }, [plan, contributions, visible]);
  // Show already-received text on mount (including virtualizer remounts);
  // smooth only subsequent arrivals, never replay a paragraph from empty.
  const controller = useLiveReveal(plan ?? "", streaming && reveal);
  // Stable components map: a new reference makes ReactMarkdown discard its
  // HAST tree and re-parse the whole document.
  const hostComponents = useMemo<Components>(
    () => ({
      span: ({ node, className, children, ...rest }) => {
        const start = node?.properties.dataStreamStart;
        // Forward every other prop (style, aria-hidden, ...): KaTeX positions
        // superscripts, fractions and radicals with inline styles like
        // `style="top:-3.06em"` on bare spans — dropping them collapses the
        // whole formula onto the baseline with overlapping glyphs.
        return typeof start === "number" && typeof children === "string"
          ? <RevealText controller={controller} start={start}>{children}</RevealText>
          : <span className={className} {...rest}>{children}</span>;
      },
      img: ({ src, alt, title }) => (
        <MarkdownImage src={src} alt={alt} title={title} workspacePath={workspacePath} />
      ),
      a: ({ href, className, children }) => {
        const url = href ?? "";
        if (isFileLinkUrl(url)) {
          return (
            <FileLink href={url} path={decodeFileLink(url)} workspacePath={workspacePath}>
              {children}
            </FileLink>
          );
        }
        if (/^(https?:|mailto:)/.test(url)) {
          return (
            <a
              href={url}
              onClick={(event) => {
                event.preventDefault();
                event.stopPropagation();
                openExternalUrl(url);
              }}
            >
              {children}
            </a>
          );
        }
        // A relative/absolute link target that is itself a file path.
        const pdf = localPdfPath(url);
        if (pdf && className === "md-pdf-link") {
          return <PdfAttachment key={pdf} path={pdf} workspacePath={workspacePath}>{children}</PdfAttachment>;
        }
        if (pdf || (url && isLinkableFilePath(url))) {
          return (
            <FileLink href={url} path={pdf ?? url} workspacePath={workspacePath}>
              {children}
            </FileLink>
          );
        }
        // Unrecognized or blocked scheme (blanked by urlTransform, file:,
        // in-page "#" which would hit HashRouter, ...): render the label as
        // plain text, never a navigable anchor.
        return <span>{children}</span>;
      },
      code: ({ node, className, children }) => {
        const tokens = node && codeTokens(node);
        if (tokens) return <code className={className}><HighlightedTokens tokens={tokens} /></code>;
        // Block code (inside <pre>) carries the hljs class — leave it alone.
        if (className) return <code className={className}>{children}</code>;
        const value = extractText(children).trim();
        if (!value || !isLinkableFilePath(value)) return <code>{children}</code>;
        return (
          <FileLink href={toFileLink(value)} path={value} workspacePath={workspacePath}>
            <code>{children}</code>
          </FileLink>
        );
      },
      pre: ({ children }) => <CodeBlock>{children}</CodeBlock>,
      // GitHub-style alert (`> [!NOTE]` …): the remark plugin stamps the
      // className onto the blockquote; a plain quote keeps the flattened
      // Codex-style flow.
      blockquote: ({ node, children }) => {
        const alertType = isAlertClassName(node?.properties?.className);
        return alertType ? (
          <blockquote className={`md-alert md-alert-${alertType}`}>
            <AlertTitle type={alertType} />
            {children}
          </blockquote>
        ) : (
          <blockquote>{children}</blockquote>
        );
      },
    }),
    [workspacePath, controller],
  );
  // Plugin pipeline contributions (plan §4.2 #5): host defaults first, then
  // each plugin's in registration order. Plugin halves arrive as `unknown[]`
  // — blob bundles can't share the host's unified/react-markdown type
  // identities — so the merged lists are asserted back to ReactMarkdown's
  // prop type once, here at the boundary.
  const remarkPlugins = useMemo(
    () =>
      [
        ...REMARK_PLUGINS,
        ...contributions.flatMap((c) => c.remarkPlugins ?? []),
      ] as PluginListProp,
    [contributions],
  );
  // Reveal spans and third-party plugins need the complete highlight tree.
  const directTokensFrom = large && builtInOnly ? PROGRESSIVE_MARKDOWN_FROM : undefined;
  const chunkRehypePlugins = useMemo(
    () =>
      [
        restoreMathDollars,
        chatPdfAttachments,
        rehypeKatex,
        [cachedHighlight, { streaming: false, directTokensFrom }],
        ...contributions.flatMap((c) => c.rehypePlugins ?? []),
      ] as PluginListProp,
    [contributions, cachedHighlight, directTokensFrom],
  );
  const rehypePlugins = useMemo(
    () =>
      [
        // Math first: a display formula arrives as a code block
        // (`language-math`), and the highlighter below would otherwise try to
        // syntax-highlight the TeX as if it were source code. The dollar
        // restore runs before KaTeX so nested `$...$` reaches the renderer.
        restoreMathDollars,
        chatPdfAttachments,
        rehypeKatex,
        [cachedHighlight, { streaming, directTokensFrom }],
        ...contributions.flatMap((c) => c.rehypePlugins ?? []),
      ] as PluginListProp,
    [contributions, cachedHighlight, streaming, directTokensFrom],
  );
  // Later wins: plugin component overrides may intentionally shadow host
  // keys, and later registrations shadow earlier ones.
  const components = useMemo<Components>(() => {
    let merged = hostComponents;
    for (const contrib of contributions) {
      if (contrib.components) merged = { ...merged, ...contrib.components };
    }
    return merged;
  }, [hostComponents, contributions]);

  return (
    <div className="prose-chat text-body-regular text-text-primary">
      {!showMarkdown ? (
        <div className="whitespace-pre-wrap [overflow-wrap:anywhere]">{text}</div>
      ) : large ? (
        chunks.map((chunk, index) => {
          const isGrowingTail = streaming && index === chunks.length - 1;
          return index < mountedChunks ? (
            <MarkdownChunk
              key={chunk.start}
              text={chunk.text}
              builtInOnly={builtInOnly}
              growing={isGrowingTail}
              remarkPlugins={remarkPlugins}
              rehypePlugins={isGrowingTail ? rehypePlugins : chunkRehypePlugins}
              components={components}
            />
          ) : (
            <div className="md-chunk" key={chunk.start} aria-busy="true">
              <div className="whitespace-pre-wrap [overflow-wrap:anywhere]">{chunk.text}</div>
            </div>
          );
        })
      ) : plan ? (
        plan.parts.map(part => (
          <LivePart
            key={part.start}
            part={part}
            remarkPlugins={remarkPlugins}
            rehypePlugins={rehypePlugins}
            components={components}
          />
        ))
      ) : (
        <MemoMarkdown
          remarkPlugins={remarkPlugins}
          rehypePlugins={rehypePlugins}
          components={components}
          urlTransform={transformMarkdownUrl}
        >
          {mathText}
        </MemoMarkdown>
      )}
    </div>
  );
});

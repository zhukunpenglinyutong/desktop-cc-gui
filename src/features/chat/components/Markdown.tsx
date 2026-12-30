import {
  isValidElement,
  memo,
  startTransition,
  useEffect,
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
import { restoreMathDollars } from "./math-delimiters";
import { RevealText } from "./reveal-text";
import type { StreamReveal } from "./stream-reveal";
import { useTimelineVisible } from "./timeline-visibility";
import type { LiveMarkdown } from "./live-markdown";
import { afterPaint, PROGRESSIVE_MARKDOWN_FROM, useMarkdownSource } from "./use-markdown-source";
import { codeTokens, createCachedHighlighter, fenceTokens, sharedCachedHighlighter } from "./cached-highlight";
import { readLongFence } from "./long-fence";
import { openExternal } from "@/lib/platform";
import { useTranslation } from "react-i18next";
import Copy from "lucide-react/dist/esm/icons/copy";
import Check from "lucide-react/dist/esm/icons/check";
import { useCopied } from "@/hooks/use-copied";
import { markdownRegistry, useRegistry, type MarkdownRendererDef } from "@ccgui/plugin-sdk";
import { FileLinkContextMenu } from "./FileLinkContextMenu";
import {
  imageCacheKey,
  isDirectImageSource,
  loadMarkdownImage,
  markdownImageCache,
} from "./markdown-image-source";
import { transformMarkdownUrl } from "./markdown-url";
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

function openExternalUrl(url: string) {
  openExternal(url);
}

function MarkdownImage({
  src,
  alt = "",
  title,
  workspacePath,
}: {
  src?: string;
  alt?: string;
  title?: string;
  workspacePath: string;
}) {
  const source = src ?? "";
  const direct = isDirectImageSource(source);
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
  if (!imageUrl) {
    return alt ? <span className="md-image-fallback">{alt}</span> : null;
  }
  return <img src={imageUrl} alt={alt} title={title} className="md-image" loading="lazy" />;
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

function renderMarkdownLink(url: string, children: ReactNode, workspacePath: string) {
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
  if (url && isLinkableFilePath(url)) {
    return (
      <FileLink href={url} path={url} workspacePath={workspacePath}>
        {children}
      </FileLink>
    );
  }
  // Unrecognized or blocked scheme (blanked by urlTransform, file:,
  // in-page "#" which would hit HashRouter, ...): render the label as
  // plain text, never a navigable anchor.
  return <span>{children}</span>;
}

function useHostComponents(workspacePath: string, controller: StreamReveal) {
  // Stable components map: a new reference makes ReactMarkdown discard its
  // HAST tree and re-parse the whole document.
  return useMemo<Components>(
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
      a: ({ href, children }) => renderMarkdownLink(href ?? "", children, workspacePath),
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
}

function useMarkdownPipeline(
  hostComponents: Components,
  contributions: readonly MarkdownRendererDef[],
  large: boolean,
  streaming: boolean,
) {
  const builtInOnly = contributions.length === 0;
  // Both rehype plugins and component overrides can mutate highlighted nodes.
  const cachedHighlight = useMemo(
    () =>
      builtInOnly
        ? sharedCachedHighlighter
        : createCachedHighlighter(undefined, { entries: 0, characters: 0 }),
    [builtInOnly],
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
  return { components, remarkPlugins, rehypePlugins, chunkRehypePlugins };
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
  const {
    text, mathText, chunks, large, showMarkdown, mountedChunks, plan, controller, builtInOnly,
  } = useMarkdownSource(source, streaming, contributions);
  const hostComponents = useHostComponents(workspacePath, controller);
  const { components, remarkPlugins, rehypePlugins, chunkRehypePlugins } =
    useMarkdownPipeline(hostComponents, contributions, large, streaming);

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

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import FileImage from "lucide-react/dist/esm/icons/file-image";
import { ipc } from "@/lib/ipc";
import { ImageLightbox } from "@/components/base/image-lightbox";
import { fileName } from "@/features/files/store";
import { SAFE_DATA_IMAGE_URL, toolImageSource } from "./raster-image";
import { useTimelineVisible } from "./timeline-visibility";

/** History pages reference stored images by content hash instead of shipping
 * base64 inline (see `src-tauri/src/history/images.rs`). */
const IMAGE_REF_PREFIX = "ccgui-image:";
const IMAGE_REF_UNAVAILABLE = "ccgui-image:unavailable";

function isStoreRef(ref: string): boolean {
  return ref.startsWith(IMAGE_REF_PREFIX) && ref !== IMAGE_REF_UNAVAILABLE;
}

/** Resolved thumbnails of store references. A reference names immutable
 * content, so a remount (virtualized timeline scroll, tab switch) paints the
 * cached thumbnail at once instead of asking the backend again. LRU-bounded
 * by count and size: an undecodable image falls back to its original. */
const THUMB_CACHE_MAX_ENTRIES = 48;
const THUMB_CACHE_MAX_CHARS = 16_000_000;
const thumbCache = new Map<string, string>();
type ThumbListener = (url: string | null) => void;
const pendingThumbs = new Map<string, Set<ThumbListener>>();
let thumbCacheChars = 0;

function cachedThumb(ref: string): string | undefined {
  const url = thumbCache.get(ref);
  if (url !== undefined) {
    thumbCache.delete(ref);
    thumbCache.set(ref, url);
  }
  return url;
}

function rememberThumb(ref: string, url: string): void {
  if (url.length > THUMB_CACHE_MAX_CHARS) return;
  const previous = thumbCache.get(ref);
  if (previous !== undefined) {
    thumbCache.delete(ref);
    thumbCacheChars -= previous.length;
  }
  thumbCache.set(ref, url);
  thumbCacheChars += url.length;
  for (const [key, value] of thumbCache) {
    if (thumbCache.size <= THUMB_CACHE_MAX_ENTRIES && thumbCacheChars <= THUMB_CACHE_MAX_CHARS) break;
    thumbCache.delete(key);
    thumbCacheChars -= value.length;
  }
}

/** Share a cold read across rows. Listeners can detach on unmount even
 * when the IPC promise never settles. Cap the tracked references too. */
function loadThumb(ref: string): Set<ThumbListener> {
  const pending = pendingThumbs.get(ref);
  if (pending) return pending;
  const listeners = new Set<ThumbListener>();
  if (pendingThumbs.size < THUMB_CACHE_MAX_ENTRIES) pendingThumbs.set(ref, listeners);
  const settle = (url: string | null) => {
    if (pendingThumbs.get(ref) === listeners) pendingThumbs.delete(ref);
    if (url !== null) rememberThumb(ref, url);
    for (const notify of listeners) notify(url);
    listeners.clear();
  };
  void ipc.loadSessionImage(ref, false).then(settle, () => settle(null));
  return listeners;
}

/** URLs known without a request: data URLs, unavailable markers, cached thumbnails. */
function knownUrls(images: string[]): Record<string, string | null> {
  const known: Record<string, string | null> = {};
  for (const ref of images) {
    if (ref.startsWith("data:")) known[ref] = ref;
    else if (ref === IMAGE_REF_UNAVAILABLE) known[ref] = null;
    else if (isStoreRef(ref)) {
      const cached = cachedThumb(ref);
      if (cached !== undefined) known[ref] = cached;
    }
  }
  return known;
}

/** Display name for an image ref; data URLs carry no filename. */
function imageName(ref: string): string {
  if (ref.startsWith("data:") || ref.startsWith(IMAGE_REF_PREFIX)) return "image";
  return fileName(ref);
}

// Rows share a modal surface. A new click retires the previous row's
// pending or open preview, without caching the original in this map.
const closeActivePreview = new WeakMap<Document, () => void>();

function useImagePreview(images: string[], toolResult: boolean) {
  const [zoom, setZoom] = useState<{ src: string; name: string } | null>(null);
  const previewRequest = useRef<{ ref: string; owner: Document } | null>(null);
  const release = useCallback(() => {
    const request = previewRequest.current;
    if (!request) return;
    closeActivePreview.delete(request.owner);
    previewRequest.current = null;
  }, []);
  const close = useCallback(() => {
    release();
    setZoom(null);
  }, [release]);
  // A kept-alive timeline hides with visibility:hidden; a modal <dialog> left
  // open in it stays modal but invisible and blocks the whole window. Also
  // invalidate in-flight originals so returning to the tab cannot reopen it.
  const timelineVisible = useTimelineVisible();
  useLayoutEffect(() => {
    if (previewRequest.current && (!timelineVisible || !images.includes(previewRequest.current.ref))) close();
  }, [images, timelineVisible, close]);
  useLayoutEffect(() => release, [release]);

  const open = (owner: Document, ref: string, url: string, name: string) => {
    if (!timelineVisible) return;
    closeActivePreview.get(owner)?.();
    const request = { ref, owner };
    previewRequest.current = request;
    closeActivePreview.set(owner, close);
    const show = (src: string) => {
      if (previewRequest.current !== request) return;
      setZoom({ src: toolResult && !SAFE_DATA_IMAGE_URL.test(src) ? url : src, name });
    };
    if (!isStoreRef(ref)) {
      show(url);
      return;
    }
    // Only the latest selection can open the original or its fallback.
    void ipc.loadSessionImage(ref, true).then(show, () => show(url));
  };
  return { zoom, open, close, timelineVisible };
}

function useThumbnailUrls(images: string[], toolResult: boolean) {
  // ref -> resolved URL; absent = still loading, null = unreadable.
  const [urls, setUrls] = useState<Record<string, string | null>>(() => knownUrls(images));
  useEffect(() => {
    let cancelled = false;
    const unsubscribe: Array<() => void> = [];
    const initial = knownUrls(images);
    setUrls(initial);
    for (const ref of images) {
      if (Object.hasOwn(initial, ref)) continue;
      const update: ThumbListener = (url) => {
        if (!cancelled) setUrls((prev) => ({ ...prev, [ref]: url }));
      };
      if (toolResult && (!isStoreRef(ref) || !toolImageSource(ref))) {
        update(null);
      } else if (isStoreRef(ref)) {
        const listeners = loadThumb(ref);
        listeners.add(update);
        unsubscribe.push(() => listeners.delete(update));
      } else {
        void ipc.readFile(ref).then(
          (content) => update(content.kind === "image" ? content.dataUrl : null),
          () => update(null),
        );
      }
    }
    return () => {
      cancelled = true;
      for (const detach of unsubscribe) detach();
    };
  }, [images, toolResult]);
  return urls;
}

function ImageThumbnail({
  source, resolved, toolResult, open,
}: {
  source: string;
  resolved: string | null | undefined;
  toolResult: boolean;
  open: ReturnType<typeof useImagePreview>["open"];
}) {
  const url = toolResult && resolved && !SAFE_DATA_IMAGE_URL.test(resolved) ? null : resolved;
  const name = imageName(source);
  if (url === undefined) {
    return (
      <div
        className="h-24 w-32 animate-pulse rounded-lg bg-white/20"
        aria-hidden
      />
    );
  }
  if (url === null) {
    return (
      <span
        className={toolResult
          ? "inline-flex items-center gap-1 text-caption-1-medium text-text-tertiary"
          : "inline-flex items-center gap-1 rounded-md bg-white/15 px-2 py-1 text-caption-1-medium text-text-white/80"}
        title={source.startsWith("data:") || isStoreRef(source) ? undefined : source}
      >
        <FileImage className="size-3.5" aria-hidden />
        {name}
      </span>
    );
  }
  return (
    <button
      type="button"
      onClick={(event) => open(event.currentTarget.ownerDocument, source, url, name)}
      className="cursor-zoom-in overflow-hidden rounded-lg"
      aria-label={name}
    >
      <img
        src={url}
        alt={name}
        className="max-h-48 max-w-64 rounded-lg object-cover"
        loading="lazy"
      />
    </button>
  );
}

/** Image attachments of one user message. Data URLs render directly; stored
 * history images resolve to a thumbnail through `load_session_image`; file
 * paths resolve through `read_file`. Unreadable files (e.g. pasted images
 * swept at startup) degrade to a filename chip. Clicking a thumbnail opens
 * the lightbox, which asks for the original only at that point. */
export function MessageImages({ images, toolResult = false }: { images: string[]; toolResult?: boolean }) {
  const { zoom, open, close, timelineVisible } = useImagePreview(images, toolResult);
  const urls = useThumbnailUrls(images, toolResult);
  return (
    <>
      <div className="flex flex-wrap gap-2 pb-1.5">
        {images.map((ref) => (
          <ImageThumbnail key={ref} source={ref} resolved={urls[ref]} toolResult={toolResult} open={open} />
        ))}
      </div>
      {zoom && timelineVisible && (
        <ImageLightbox src={zoom.src} name={zoom.name} onClose={close} />
      )}
    </>
  );
}

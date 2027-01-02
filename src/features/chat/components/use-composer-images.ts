import { useCallback, useMemo } from "react";
import { useTranslation } from "react-i18next";
import { ipc } from "@/lib/ipc";
import { fileName } from "@/features/files/store";
import { dataUrlBytes, imageDimensions } from "@/utils/image-meta";
import { useChatStore } from "../store";
import {
  EMPTY_ATTACHMENTS,
  isEmptyAttachments,
  resolveAttachmentKey,
  type AttachmentPreview,
  type ComposerAttachments,
} from "../store/attachments";

/** Extensions routed through the path-based image pipeline; anything else a
 *  user picks becomes an @mention instead of an attachment. */
export const IMAGE_EXTENSIONS = ["png", "jpg", "jpeg", "gif", "webp"];

export type { AttachmentPreview };

/** Composer image attachments: the attached image paths, their chip
 *  thumbnails, and clipboard-paste handling.
 *
 * The state lives in the chat store, keyed by sessionKey — NOT in local
 * useState. One ChatConversation instance serves every session the tab strip
 * and the split panes show (switching tabs only swaps its `active` prop), so
 * instance state would hand session A's pictures to session B. Text drafts
 * are per-key for the same reason; attachments must match. With no tab open
 * the key is "" (the unbound key, like the unbound draft): the composer stays
 * editable, and startNewChat hands that slice to the chat it opens.
 *
 * Thumbnail URLs are data URLs from the backend's readFile — the asset
 * protocol scope denies ~/.ccgui-next (app home holds secrets), so asset://
 * thumbnails of pasted images would be blocked. Same pipeline MessageImages
 * uses.
 *
 * Clipboard images are blobs without a path: persist them via the backend
 * so they flow through the same path-based pipeline every engine consumes
 * (codex -i, kimi path injection, pi/omp @file, claude/grok base64). */
export interface ComposerImages {
  images: string[];
  /** path → { preview-url, display name } for attachment chip thumbnails. */
  previews: Record<string, AttachmentPreview>;
  imageError: string | null;
  removeImage: (path: string) => void;
  clearImages: () => void;
  pasteImages: (files: File[]) => void;
  importImageFiles: (paths: string[], supported: boolean) => void;
  dismissImageError: () => void;
}

/** An attachment dropped in from a file dialog or the OS is only a path until
 *  its thumbnail lands; the reader fills these in afterwards. */
function withImages(
  current: ComposerAttachments,
  paths: string[],
): ComposerAttachments {
  if (paths.length === 0) return current;
  const images = new Set([...current.images, ...paths]);
  if (images.size === current.images.length && current.error === null) return current;
  return { ...current, images: [...images], error: null };
}

export function useAttachmentKey(sessionKey: string, workspacePath?: string) {
  /** Move-log position read in the same render as `sessionKey`: the pair says
   *  "this key, as of this move". Uploads replay only later moves. Reading
   *  the position at call time instead would skip a move made between the
   *  render and the call — "Add → Files" awaits the native dialog, and a
   *  clipboard paste awaits the file snapshot, with the click-time callbacks.
   *  Moves are rare, so re-creating the callbacks on each one is cheap. */
  const keySeq = useChatStore((s) => s.composerAttachmentMoves.seq);

  // A stale dialog can call even the synchronous error path. Resolve every
  // callback against its own render and stop before further IPC on removal.
  return useCallback(() => {
    const state = useChatStore.getState();
    const key = resolveAttachmentKey(state.composerAttachmentMoves, sessionKey, keySeq);
    if (key === null || state.archivedSessionKeys[key]) return null;
    const source = state.bySession[key]?.recoveredInput?.source;
    return source && workspacePath !== undefined && source.workspacePath !== workspacePath ? null : key;
  }, [sessionKey, keySeq, workspacePath]);
}

function useAttachmentTarget(sessionKey: string, workspacePath?: string) {
  const target = useAttachmentKey(sessionKey, workspacePath);
  const setComposerAttachments = useChatStore((s) => s.setComposerAttachments);
  const update = useCallback(
    (fn: (current: ComposerAttachments) => ComposerAttachments) => {
      const key = target();
      if (key === null) return false;
      const current = useChatStore.getState().composerAttachments[key] ?? EMPTY_ATTACHMENTS;
      const next = fn(current);
      if (next !== current) setComposerAttachments(key, next);
      return true;
    },
    [target, setComposerAttachments],
  );

  return { target, update };
}

type AttachmentTarget = ReturnType<typeof useAttachmentTarget>;

function useAttachmentControls(update: AttachmentTarget["update"]) {
  /** Drop one attachment and its preview. */
  const removeImage = useCallback((path: string) => {
    update((current) => {
      if (!current.images.includes(path) && !(path in current.previews)) {
        return current;
      }
      const previews = { ...current.previews };
      delete previews[path];
      return {
        ...current,
        images: current.images.filter((p) => p !== path),
        previews,
      };
    });
  }, [update]);

  /** Clear all attachments (on submit). */
  const clearImages = useCallback(() => {
    update((current) => (isEmptyAttachments(current) ? current : EMPTY_ATTACHMENTS));
  }, [update]);

  /** Dismiss the paste-error banner without clearing attachments. */
  const dismissImageError = useCallback(() => {
    update((current) => (current.error === null ? current : { ...current, error: null }));
  }, [update]);

  return { removeImage, clearImages, dismissImageError };
}

async function readPreview(path: string, name: string): Promise<AttachmentPreview | null> {
  const content = await ipc.readFile(path);
  if (content.kind !== "image" || !content.dataUrl) return null;
  const url = content.dataUrl;
  const dims = await imageDimensions(url);
  return {
    url,
    name,
    width: dims?.width,
    height: dims?.height,
    size: dataUrlBytes(url) ?? undefined,
  };
}

function useAttachmentPreview(update: AttachmentTarget["update"]) {
  return useCallback((path: string, name: string) => {
    void readPreview(path, name).then((preview) => {
      if (!preview) return;
      // A delayed thumbnail cannot resurrect a removed chip or a deleted tab.
      update((current) => current.images.includes(path)
        ? { ...current, previews: { ...current.previews, [path]: preview } }
        : current,
      );
    }).catch(() => {
      // Unreadable and oversized files still have a usable filename chip.
    });
  }, [update]);
}

type ImageSource = AttachmentTarget & { loadPreview: ReturnType<typeof useAttachmentPreview> };

function readClipboardImage(file: File, onLoad: (base64: string) => void, onError: (error: unknown) => void) {
  const reader = new FileReader();
  reader.onload = () => {
    const dataUrl = typeof reader.result === "string" ? reader.result : "";
    const base64 = dataUrl.slice(dataUrl.indexOf(",") + 1);
    if (base64) onLoad(base64);
  };
  reader.onerror = () => onError(reader.error ?? new DOMException("NotReadableError"));
  try {
    reader.readAsDataURL(file);
  } catch (error) {
    onError(error);
  }
}

function useImagePaste({ target, update, loadPreview }: ImageSource) {
  const { t } = useTranslation();
  return useCallback(
    (files: File[]) => {
      if (!update((current) => (current.error === null ? current : { ...current, error: null }))) return;
      const fail = (error: unknown) => {
        update((current) => ({
          ...current,
          error: t("chat.imagePasteFailed", { message: String(error) }),
        }));
      };
      for (const file of files) {
        const ext = file.type.split("/")[1]?.toLowerCase() ?? "png";
        if (!IMAGE_EXTENSIONS.includes(ext)) continue;
        const name = file.name || `pasted-image.${ext}`;
        readClipboardImage(file, (base64) => {
          if (target() === null) return;
          void ipc.savePastedImage(base64, ext).then((path) => {
            if (update((current) => withImages(current, [path]))) loadPreview(path, name);
          }).catch(fail);
        }, fail);
      }
    },
    [target, t, update, loadPreview],
  );
}

/** Import user-picked image files: copy them into the app sandbox (picked
 * paths live outside it, so the engines' path-based pipeline cannot read
 * them in place), then attach with chip previews. `supported` gates engines
 * without image input. */
function useImageImport({ target, update, loadPreview }: ImageSource) {
  const { t } = useTranslation();
  return useCallback(
    (paths: string[], supported: boolean) => {
      if (!supported) {
        update((current) => ({
          ...current,
          error: t("chat.imagesUnsupported"),
        }));
        return;
      }
      if (target() === null) return;
      ipc
        .importAttachments([...new Set(paths)])
        .then((imported) => {
          if (!update((current) => withImages(current, imported))) return;
          for (const path of new Set(imported)) {
            loadPreview(path, fileName(path));
          }
        })
        .catch((err) =>
          update(
            (current) => ({
              ...current,
              error: t("chat.imageImportFailed", { message: String(err) }),
            }),
          ),
        );
    },
    [target, t, update, loadPreview],
  );
}

export function useComposerImages(sessionKey: string, workspacePath?: string): ComposerImages {
  const attachments = useChatStore(
    (s) => s.composerAttachments[sessionKey] ?? EMPTY_ATTACHMENTS,
  );
  const destination = useAttachmentTarget(sessionKey, workspacePath);
  const { removeImage, clearImages, dismissImageError } = useAttachmentControls(destination.update);
  const loadPreview = useAttachmentPreview(destination.update);
  const pasteImages = useImagePaste({ ...destination, loadPreview });
  const importImageFiles = useImageImport({ ...destination, loadPreview });

  return useMemo(
    () => ({
      images: attachments.images,
      previews: attachments.previews,
      imageError: attachments.error,
      removeImage,
      clearImages,
      pasteImages,
      importImageFiles,
      dismissImageError,
    }),
    [
      attachments,
      removeImage,
      clearImages,
      pasteImages,
      importImageFiles,
      dismissImageError,
    ],
  );
}

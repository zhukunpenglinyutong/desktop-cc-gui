import { useCallback, type MouseEvent, type ReactNode, type RefObject } from "react";
import { useTranslation } from "react-i18next";
import type { Virtualizer } from "@tanstack/react-virtual";
import { useFilesStore } from "./store";
import { TreeRow, type VisibleNode } from "./FileTreeRow";
import { useChatStore } from "@/features/chat/store";

interface FileTreeBodyProps {
  virtualizer: Virtualizer<HTMLDivElement, Element>;
  visible: VisibleNode[];
  parentRef: RefObject<HTMLDivElement>;
  children?: ReactNode;
  onContextMenu: (event: MouseEvent<HTMLElement>, node: VisibleNode) => void;
}

/**
 * The workspace root is a fixed header outside the descendant scroller.
 * Virtual offsets and measurements therefore describe child rows only.
 */
export function FileTreeBody({ virtualizer, visible, parentRef, children, onContextMenu }: FileTreeBodyProps) {
  const { t } = useTranslation();
  const root = useFilesStore((s) => s.root);
  const dirErrors = useFilesStore((s) => s.dirErrors);
  const loadingDirs = useFilesStore((s) => s.loadingDirs);
  const selectedPath = useFilesStore((s) => s.selectedPath);
  const ensureDir = useFilesStore((s) => s.ensureDir);
  const toggleCompactDir = useFilesStore((s) => s.toggleCompactDir);
  const selectPath = useFilesStore((s) => s.selectPath);
  const openFile = useFilesStore((s) => s.openFile);

  // Hover "+" on a row: insert an @path mention into the active chat's
  // composer (renders there as an inline chip). Files and folders alike.
  const handleMention = useCallback(
    (path: string) => useChatStore.getState().requestMention(path),
    [],
  );

  const rootError = root ? dirErrors[root] : undefined;
  const rootLoading = root ? !!loadingDirs[root] : false;

  const rootNode = visible[0]?.path === root ? visible[0] : undefined;
  const virtualItems = virtualizer.getVirtualItems();

  return (
    <>
      {rootNode && (
        <div
          data-file-tree-root
          className="min-w-0 shrink-0 overflow-hidden bg-background-primary-default px-1 pt-1"
        >
          <TreeRow
            node={rootNode}
            selected={selectedPath === rootNode.path}
            isRoot
            onToggleDir={toggleCompactDir}
            onOpenFile={openFile}
            onSelectDir={selectPath}
            onContextMenu={onContextMenu}
            onMention={handleMention}
            mentionLabel={t("files.addToChat")}
          />
        </div>
      )}
      <div ref={parentRef} data-file-tree-scroll className="min-h-0 min-w-0 flex-1 overflow-auto pb-1">
        {rootError ? (
          <div className="flex flex-col items-start gap-2 px-3 py-2">
            <p className="text-caption-1-regular text-text-error-primary break-all">{rootError}</p>
            <button
              type="button"
              onClick={() => void ensureDir(root)}
              className="text-caption-1-medium text-text-secondary underline underline-offset-2 hover:text-text-primary"
            >
              {t("common.refresh")}
            </button>
          </div>
        ) : rootLoading && visible.length <= 1 ? (
          <p className="px-3 py-2 text-caption-1-regular text-text-tertiary">{t("common.loading")}</p>
        ) : visible.length === 0 ? (
          <p className="px-3 py-2 text-caption-1-regular text-text-tertiary">{t("files.emptyTree")}</p>
        ) : (
          <div style={{ height: virtualizer.getTotalSize(), position: "relative" }}>
            {virtualItems.map((vi) => {
              const node = visible[vi.index + 1];
              return (
                <div
                  key={node.path}
                  data-index={vi.index}
                  ref={virtualizer.measureElement}
                  style={{
                    position: "absolute",
                    top: 0,
                    left: 0,
                    width: "100%",
                    transform: `translateY(${vi.start}px)`,
                  }}
                  className="px-1"
                >
                  <TreeRow
                    node={node}
                    selected={selectedPath === node.path}
                    isRoot={false}
                    onToggleDir={toggleCompactDir}
                    onOpenFile={openFile}
                    onSelectDir={selectPath}
                    onContextMenu={onContextMenu}
                    onMention={handleMention}
                    mentionLabel={t("files.addToChat")}
                  />
                </div>
              );
            })}
          </div>
        )}
        {children}
      </div>
    </>
  );
}

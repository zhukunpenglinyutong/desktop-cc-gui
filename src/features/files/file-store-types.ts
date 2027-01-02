import type { StoreApi } from "zustand";
import type { DirEntry, FileContent, FileTreeColor, RepositorySummary, SessionMeta } from "@/lib/ipc";
import type { FileLineRange } from "./text-reference";

/** In-app copy/paste clipboard for tree items (path-based; paste copies). */
export interface TreeClipboard {
  path: string;
  isDir: boolean;
  /** OS clipboard generation read right after this item's Copy tried to put
   *  it on the system clipboard, whether or not that write landed. `null`:
   *  the platform keeps no generation; absent: not known. Rename remaps
   *  `path` and keeps this, so Paste can tell the item is still the newest
   *  copy (`choosePasteSource`). */
  osChangeCount?: number | null;
}

export interface OpenFileState {
  path: string;
  /** Stable across renames. Closing the tab retires this editor identity. */
  editorId?: number;
  /** null while the first read is in flight. */
  content: FileContent | null;
  loading: boolean;
  /** Preserve an explicit encoding when an in-flight read needs a new path. */
  loadingEncoding?: "utf-8" | "gbk";
  error: string | null;
  /** Bumped on every successful (re)load so the editor resets its draft. */
  loadNonce: number;
  /** Native session tabs are keyed by identity, not a shared database path. */
  session?: Pick<SessionMeta, "engine" | "sessionId" | "workspacePath" | "remote" | "remotePath">;
  sourcePath?: string;
  /** Version of the native document currently backing this editor draft. */
  version?: string;
  saving?: boolean;
  name?: string;
}

export type ExternalEditorLaunch =
  | { status: "opening"; promise: Promise<void> }
  | { status: "opened" }
  | { status: "error"; error: string };

export type FileSide = "left" | "right";
/** Text references select complete lines. Source symbols select exactly
 * one identifier, at a zero-based UTF-16 column within the target line. */
type FileLocation = FileLineRange & { symbol?: { name: string; column: number } };
export interface FileSplit {
  side: FileSide;
  focus: "chat" | "editor";
}

export interface FilesStore {
  /** Folder the tree is rooted at; "" = unset. Persisted to localStorage. */
  root: string;
  /** dirPath -> loaded children (dirs first; backend sorts). Missing = not fetched. */
  children: Record<string, DirEntry[]>;
  loadingDirs: Record<string, true>;
  dirErrors: Record<string, string>;
  expanded: Record<string, true>;
  /** Exact nested repository root -> compact Git status (branch + counts). */
  repositories: Record<string, RepositorySummary>;
  /** Loaded level -> per-file git color ("modified" / "untracked"). */
  fileColors: Record<string, Record<string, FileTreeColor>>;
  /** Currently selected tree node (file or dir). */
  selectedPath: string | null;
  /** Whether the selected tree node is a directory. */
  selectedIsDir: boolean;
  /** Open file tabs, in tab order. */
  openFiles: string[];
  /** Per-tab load state keyed by absolute path. */
  fileStates: Record<string, OpenFileState>;
  /** The visible file is independent of which side owns the tab shortcuts. */
  activeFilePath: string | null;
  fileSplit: FileSplit | null;
  lineLocation: (FileLocation & { path: string }) | null;
  /** Paths with unsaved editor drafts (reported by EditorPane). */
  dirtyPaths: Record<string, true>;
  /** Session-identity launch state survives reloads and pending tab reopens. */
  externalEditorLaunches: Record<string, ExternalEditorLaunch>;
  /** Tree item staged by the context menu's Copy; consumed by Paste. */
  clipboard: TreeClipboard | null;
  /** Folder the workspace file search is scoped to (absolute); null = closed. */
  searchRoot: string | null;

  setRoot: (path: string) => void;
  ensureDir: (path: string) => Promise<void>;
  toggleDir: (path: string) => Promise<void>;
  toggleCompactDir: (paths: string[]) => Promise<void>;
  /** Expand `path` and every folder above it, then load it. A merged
   *  single-chain row only opens when all of its folders are expanded. */
  revealDir: (path: string) => Promise<void>;
  expandLoadedDirs: () => void;
  collapseAllDirs: () => void;
  /** Re-fetch a directory only if it has been loaded before. */
  invalidateDir: (path: string) => Promise<void>;
  /** Re-fetch every loaded level the tree can still show, collapsed ones
   *  included, plus open folders not loaded yet (titlebar refresh button). */
  refreshTree: () => Promise<void>;
  /** True while refreshTree is in flight. */
  refreshing: boolean;
  loadGitStatus: (levels: Record<string, DirEntry[]>) => Promise<void>;
  selectPath: (path: string | null, isDir?: boolean) => void;
  /** Open a file as a center tab (or focus its existing tab). */
  openFile: (path: string, range?: FileLocation, side?: FileSide) => Promise<void>;
  /** Open the CLI's complete native transcript in the existing editor. */
  openSessionFile: (session: SessionMeta) => Promise<void>;
  /** Ask the host's default text editor to open a stopped, local transcript. */
  openSessionFileExternally: (path: string) => Promise<void>;
  saveFile: (path: string, content: string) => Promise<string>;
  /** Switch the center area to an already-open file tab. */
  activateFile: (path: string, placement?: FileSide | "solo") => void;
  focusFileSplit: (focus: FileSplit["focus"]) => void;
  swapFileSplit: () => void;
  /** Chat navigation can leave the file beside it. Other surfaces take the full center. */
  clearActiveFile: (mode?: "keepSplit") => void;
  /** Re-read a file from disk, resetting its editor draft. */
  reloadFile: (path: string, encoding?: "utf-8" | "gbk") => Promise<void>;
  closeFile: (path: string) => void;
  /** Move an open file tab to a new position (drag-reorder in the tab strip). */
  moveOpenFile: (path: string, toIndex: number) => void;
  /** Re-point open tabs after a rename/move (content unchanged on disk). */
  remapOpenFiles: (from: string, to: string) => void;
  /** Stage a tree item for Paste. */
  setClipboard: (item: TreeClipboard | null) => void;
  /** Drop cached tree state at/under a removed path and close its tabs. */
  removeTreePath: (path: string) => void;
  /** Reserve the target until the native rename and tab migration finish. */
  renameTreeItem: (from: string, to: string) => Promise<void>;
  /** Re-key cached tree state (and open tabs) after a rename/move. */
  remapTreePath: (from: string, to: string) => void;
  /** Close every tab at or under a removed path. */
  closeFilesUnder: (path: string) => void;
  setFileDirty: (path: string, dirty: boolean) => void;
  /** Open the workspace file search scoped to `searchRoot` (absolute dir). */
  openSearch: (searchRoot: string) => void;
  /** Close the workspace file search overlay. */
  closeSearch: () => void;
}

/** Each action group gets the same store and must implement its declared keys. */
export type FileActions<Keys extends keyof FilesStore> = (
  set: StoreApi<FilesStore>["setState"],
  get: StoreApi<FilesStore>["getState"],
) => Pick<FilesStore, Keys>;

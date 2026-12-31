import { create } from "zustand";
import { useBrowserStore } from "@/features/browser/store";
import { useGitStore } from "@/features/git/store";
import { useMissionStore } from "@/features/mission/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { isCompressedCodexSession } from "@/lib/session-file";
import { useChatStore } from "@/features/chat/store";
import { useReleaseNotesTabStore } from "@/features/update/notes-tab";
import { ipc, type FileContent, type SessionFileDocument } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { installFilesBridge, readRemoteAware } from "./remote-files";
import type { ExternalEditorLaunch, FileActions, FileSide, FileSplit, FilesStore, OpenFileState } from "./file-store-types";
import {
  FILES_ROOT_KEY,
  fileName,
  pendingRename,
  persistTreeExpansion,
  readWorkspaceExpanded,
  renameTargetOpen,
  treeEditActions,
  treeExpansionActions,
  treeGitActions,
  treeLoadingActions,
  treeRefreshActions,
} from "./file-tree-state";

export type { OpenFileState, TreeClipboard } from "./file-store-types";
export { FILES_ROOT_KEY, fileName, fileTreeWorkspaceKey, joinPath, parentPath, treeLineage } from "./file-tree-state";

type SessionSource = NonNullable<OpenFileState["session"]>;

// Local IPC resolves by engine/ID. Remote IPC also requires both paths.
// A plugin's summary row may have the same ID as a real local document.
function missingRemoteSource(target: SessionSource) {
  return target.remote && (!target.remotePath?.trim() || !target.workspacePath.trim());
}

function sameSource(a: SessionSource, b: SessionSource) {
  return !!a.remote === !!b.remote &&
    (!a.remote || (a.workspacePath === b.workspacePath && a.remotePath === b.remotePath));
}

/** The native source changed on disk: re-read a conversation the chat already
 *  shows, in place, so it matches without a manual "Refresh rendering". A load
 *  still running may have read the old source, so re-read once it settles. */
function refreshLoadedConversation(target: NonNullable<OpenFileState["session"]>) {
  const key = `${target.engine}/${target.sessionId}`;
  const reload = () => {
    const chat = useChatStore.getState();
    if (!chat.bySession[key]) return;
    const meta = chat.sessions.find((s) => s.engine === target.engine && s.sessionId === target.sessionId);
    if (meta && sameSource(meta, target)) void chat.reloadSession(meta);
  };
  if (!useChatStore.getState().bySession[key]?.loading) {
    reload();
    return;
  }
  const unsubscribe = useChatStore.subscribe((state) => {
    if (state.bySession[key]?.loading) return;
    unsubscribe();
    reload();
  });
}

/** 文件抢到中心前，非文件面（差异/浏览器/插件页/插件中心/任务工作台/版本
 *  更新说明）让位。页签条的选择器（use-chat-tabs）会完整清场，但文件树、
 *  搜索和插件桥直接调 openFile 时同样得切过去——否则编辑器页签亮了，画面还
 *  停在上一个面。 */
function dismissNonFileSurfaces() {
  useGitStore.getState().closeDiff();
  useBrowserStore.getState().deactivate();
  usePluginTabsStore.getState().deactivate();
  usePluginHubStore.getState().deactivate();
  useMissionStore.getState().deactivate();
  useReleaseNotesTabStore.getState().deactivate();
}

let nextEditorId = 0;

// Commit the destination with the selected path, before any read. Neither a
// late response nor a tab rename should change where the editor is displayed.
function fileSelection(state: FilesStore, path: string, placement?: FileSide | "solo") {
  const side = placement ?? state.fileSplit?.side;
  const fileSplit: FileSplit | null = side && side !== "solo" ? { side, focus: "editor" } : null;
  return { activeFilePath: path, fileSplit };
}

const openActions: FileActions<"openFile" | "openSessionFile"> = (set, get) => ({
  openFile: async (path, range, side) => {
    const rename = !get().fileStates[path] && pendingRename(path);
    if (rename) {
      await rename;
      return get().openFile(path, range, side);
    }
    const lineLocation = range ? { path, ...range } : null;
    dismissNonFileSurfaces();
    const existing = get().fileStates[path];
    if (existing) {
      set({ ...fileSelection(get(), path, side), selectedPath: path, selectedIsDir: false, lineLocation });
      if (range && existing.error && !existing.loading) await get().reloadFile(path);
      return;
    }
    set((s) => ({
      openFiles: [...s.openFiles, path],
      fileStates: {
        ...s.fileStates,
        [path]: { path, editorId: ++nextEditorId, content: null, loading: true, error: null, loadNonce: 0 },
      },
      ...fileSelection(s, path, side),
      lineLocation,
      selectedPath: path,
      selectedIsDir: false,
    }));
    await get().reloadFile(path);
  },

  openSessionFile: async (session) => {
    if (session.engine === "agy" || isCompressedCodexSession(session)) return;
    const key = `session:${session.engine}/${session.sessionId}`;
    const existing = get().fileStates[key];
    if (missingRemoteSource(session)) {
      useChatStore.setState({ actionError: i18n.t("chat.sessionEditMissingSource") });
      return;
    }
    if (existing && (!existing.session || !sameSource(session, existing.session))) {
      useChatStore.setState({ actionError: i18n.t("chat.sessionEditOtherSource") });
      return;
    }
    dismissNonFileSurfaces();
    if (existing) {
      set(fileSelection(get(), key));
      if (!get().dirtyPaths[key] && !existing.saving) await get().reloadFile(key);
      return;
    }
    const sourcePath = (session.remote ? session.remotePath : session.filePath) ?? "";
    const target = {
      engine: session.engine,
      sessionId: session.sessionId,
      workspacePath: session.workspacePath,
      remote: session.remote,
      remotePath: session.remotePath,
    };
    set((s) => ({
      openFiles: [...s.openFiles, key],
      fileStates: {
        ...s.fileStates,
        [key]: { path: key, sourcePath, name: fileName(sourcePath), session: target, content: null, loading: true, error: null, loadNonce: 0 },
      },
      ...fileSelection(s, key),
    }));
    await get().reloadFile(key);
  },
});

const externalEditorActions: FileActions<"openSessionFileExternally"> = (set, get) => ({
  openSessionFileExternally: async (path) => {
    const target = get().fileStates[path]?.session;
    if (!target) throw new Error("Not a native session editor");
    const key = `session:${target.engine}/${target.sessionId}`;
    const current = get().externalEditorLaunches[key];
    if (current?.status === "opening") return current.promise;
    const finish = (result: Exclude<ExternalEditorLaunch, { status: "opening" }>) => {
      set((s) => {
        const launch = s.externalEditorLaunches[key];
        if (launch?.status !== "opening" || launch.promise !== promise) return s;
        const externalEditorLaunches = { ...s.externalEditorLaunches };
        if (s.fileStates[key]?.session) externalEditorLaunches[key] = result;
        else delete externalEditorLaunches[key];
        return { externalEditorLaunches };
      });
    };
    // Publish the promise before any host call or validation can settle it.
    const promise = Promise.resolve().then(async () => {
      try {
        if (target.remote || target.remotePath) throw new Error(i18n.t("files.externalEditorRemote"));
        if (["dsh", "opencode", "agy"].includes(target.engine)) {
          throw new Error(i18n.t("files.externalEditorStructured"));
        }
        const chatKey = `${target.engine}/${target.sessionId}`;
        const chat = useChatStore.getState();
        if (chat.streamingByKey[chatKey] || chat.bySession[chatKey]?.streaming) {
          throw new Error(i18n.t("chat.sessionEditRunning"));
        }
        await ipc.openSessionFileInDefaultEditor(target.engine, target.sessionId);
        finish({ status: "opened" });
      } catch (error) {
        finish({ status: "error", error: errorText(error) });
        throw error;
      }
    });
    set((s) => ({ externalEditorLaunches: { ...s.externalEditorLaunches, [key]: { status: "opening", promise } } }));
    await promise;
  },
});

const documentActions: FileActions<"saveFile" | "reloadFile"> = (set, get) => ({
  saveFile: async (path, content) => {
    const entry = get().fileStates[path];
    if (!entry?.content || entry.content.kind !== "text" || entry.content.truncated || entry.content.readOnly || entry.content.decodeError) {
      throw new Error("File is not editable");
    }
    const target = entry.session;
    let savedText = content;
    if (target) {
      if (missingRemoteSource(target)) throw new Error(i18n.t("chat.sessionEditMissingSource"));
      if (target.engine === "agy" || entry.loading || entry.saving || !entry.version) {
        throw new Error("Session file is not editable; reload it before saving");
      }
      const key = `${target.engine}/${target.sessionId}`;
      const chat = useChatStore.getState();
      if (chat.streamingByKey[key] || chat.bySession[key]?.streaming) {
        throw new Error(i18n.t("chat.sessionEditRunning"));
      }
      const pending = { ...entry, saving: true };
      set((s) => ({ fileStates: { ...s.fileStates, [path]: pending } }));
      try {
        const savedDocument: SessionFileDocument = await ipc.writeSessionFile(target.engine, target.sessionId, content, entry.version, target.remote ? target.workspacePath : undefined, target.remote ? target.remotePath : undefined);
        refreshLoadedConversation(target);
        if (get().fileStates[path] !== pending) throw new Error("The session editor changed while saving; reopen it to read the current file");
        savedText = savedDocument.text;
        const savedContent = { ...entry.content, text: savedText };
        set((s) => ({ fileStates: { ...s.fileStates, [path]: { ...pending, saving: false, sourcePath: savedDocument.path, name: savedDocument.name, version: savedDocument.version, content: savedContent } } }));
      } catch (error) {
        set((s) => s.fileStates[path] === pending
          ? { fileStates: { ...s.fileStates, [path]: { ...pending, saving: false } } }
          : s);
        if (errorText(error).includes("SESSION_EDIT_CONFLICT")) throw new Error(i18n.t("files.sessionEditConflict"));
        throw error;
      }
    } else {
      await ipc.writeFile(
        path,
        content,
        entry.content.encoding ?? "utf-8",
        entry.content.bom ?? false,
        entry.content.lineEnding ?? "lf",
      );
      set((s) => {
        const current = s.fileStates[path];
        // Closing, reloading or reopening a path retires the old editor.
        if (current !== entry || !current.content || current.loading) return s;
        return { fileStates: { ...s.fileStates, [path]: { ...current, content: { ...current.content, text: savedText } } } };
      });
    }
    return savedText;
  },

  reloadFile: async (path, encoding) => {
    const entry = get().fileStates[path];
    if (!entry || (entry.session && entry.saving)) return;
    const target = entry.session;
    // Capture ownership before notifying subscribers. A newer read (even
    // of the same path and session) replaces this object and owns the tab.
    const pending = { ...entry, loading: true, loadingEncoding: encoding, error: null };
    set((s) => ({ fileStates: { ...s.fileStates, [path]: pending } }));
    try {
      if (target && missingRemoteSource(target)) throw new Error(i18n.t("chat.sessionEditMissingSource"));
      const document = target
        ? await ipc.readSessionFile(target.engine, target.sessionId, target.remote ? target.workspacePath : undefined, target.remote ? target.remotePath : undefined)
        : null;
      const content: FileContent = document
        ? { kind: "text", text: document.text, dataUrl: null, truncated: false }
        : await readRemoteAware(path, (p) =>
            encoding !== undefined ? ipc.readFile(p, encoding) : ipc.readFile(p),
          );
      set((s) => {
        const st = s.fileStates[path];
        if (st !== pending) return s;
        return {
          fileStates: {
            ...s.fileStates,
            [path]: { ...st, ...(document ? { sourcePath: document.path, name: document.name, version: document.version } : {}), content, loading: false, loadingEncoding: undefined, loadNonce: st.loadNonce + 1 },
          },
        };
      });
    } catch (e) {
      const message = errorText(e);
      set((s) => {
        const st = s.fileStates[path];
        if (st !== pending) return s;
        return {
          fileStates: { ...s.fileStates, [path]: { ...st, loading: false, loadingEncoding: undefined, error: message } },
        };
      });
    }
  },
});

const tabActions: FileActions<
  "activateFile" | "clearActiveFile" | "focusFileSplit" | "swapFileSplit" |
  "closeFile" | "moveOpenFile" | "remapOpenFiles" | "closeFilesUnder" | "setFileDirty"
> = (set, get) => ({
  activateFile: (path, placement) => {
    if (!get().fileStates[path]) return;
    dismissNonFileSurfaces();
    set(fileSelection(get(), path, placement));
  },

  focusFileSplit: (focus) => {
    const { fileSplit } = get();
    if (fileSplit && fileSplit.focus !== focus) set({ fileSplit: { ...fileSplit, focus } });
  },

  swapFileSplit: () => {
    const { fileSplit } = get();
    if (fileSplit) set({ fileSplit: { ...fileSplit, side: fileSplit.side === "right" ? "left" : "right" } });
  },

  clearActiveFile: (mode) => {
    const { activeFilePath, fileSplit, focusFileSplit } = get();
    if (mode === "keepSplit" && fileSplit) return focusFileSplit("chat");
    if (activeFilePath !== null) set({ activeFilePath: null, fileSplit: null });
  },

  closeFile: (path) =>
    set((s) => {
      if (!s.fileStates[path]) return s;
      const openFiles = s.openFiles.filter((p) => p !== path);
      const fileStates = { ...s.fileStates };
      delete fileStates[path];
      const dirtyPaths = { ...s.dirtyPaths };
      delete dirtyPaths[path];
      const externalEditorLaunches = { ...s.externalEditorLaunches };
      if (externalEditorLaunches[path]?.status !== "opening") delete externalEditorLaunches[path];
      let activeFilePath = s.activeFilePath;
      if (activeFilePath === path) {
        const idx = s.openFiles.indexOf(path);
        // Focus the tab that slid into the closed one's slot (or the last).
        activeFilePath = openFiles[Math.min(idx, openFiles.length - 1)] ?? null;
      }
      const fileSplit = activeFilePath ? s.fileSplit : null;
      return { openFiles, fileStates, dirtyPaths, activeFilePath, fileSplit, externalEditorLaunches };
    }),
  moveOpenFile: (path, toIndex) =>
    set((s) => {
      const from = s.openFiles.indexOf(path);
      if (from < 0) return s;
      const openFiles = [...s.openFiles];
      openFiles.splice(from, 1);
      openFiles.splice(Math.max(0, Math.min(toIndex, openFiles.length)), 0, path);
      return { openFiles };
    }),

  remapOpenFiles: (from, to) => {
    if (renameTargetOpen(get().openFiles, from, to)) return;
    const pending: OpenFileState[] = [];
    set((s) => {
      const mapPath = (p: string) =>
        p === from ? to : p.startsWith(from + "/") ? to + p.slice(from.length) : p;
      if (!s.openFiles.some((p) => mapPath(p) !== p)) return s;
      const fileStates: Record<string, OpenFileState> = {};
      for (const [p, st] of Object.entries(s.fileStates)) {
        const np = mapPath(p);
        fileStates[np] = np === p ? st : { ...st, path: np };
        if (np !== p && st.loading) pending.push(fileStates[np]);
      }
      const dirtyPaths: Record<string, true> = {};
      for (const p of Object.keys(s.dirtyPaths)) dirtyPaths[mapPath(p)] = true;
      return {
        openFiles: s.openFiles.map(mapPath),
        fileStates,
        dirtyPaths,
        activeFilePath: s.activeFilePath ? mapPath(s.activeFilePath) : null,
        lineLocation: s.lineLocation ? { ...s.lineLocation, path: mapPath(s.lineLocation.path) } : null,
      };
    });
    // The old request can only settle its original path, never the new tab.
    for (const entry of pending) {
      if (get().fileStates[entry.path] === entry) void get().reloadFile(entry.path, entry.loadingEncoding);
    }
  },

  closeFilesUnder: (path) => {
    for (const p of [...get().openFiles]) {
      if (p === path || p.startsWith(path + "/")) get().closeFile(p);
    }
  },

  setFileDirty: (path, dirty) =>
    set((s) => {
      const has = !!s.dirtyPaths[path];
      if (dirty === has) return s;
      const dirtyPaths = { ...s.dirtyPaths };
      if (dirty) dirtyPaths[path] = true;
      else delete dirtyPaths[path];
      return { dirtyPaths };
    }),
});

export const useFilesStore = create<FilesStore>((set, get) => ({
  root: localStorage.getItem(FILES_ROOT_KEY) ?? "",
  children: {},
  loadingDirs: {},
  dirErrors: {},
  expanded: readWorkspaceExpanded(localStorage.getItem(FILES_ROOT_KEY) ?? ""),
  repositories: {},
  fileColors: {},
  selectedPath: null,
  selectedIsDir: false,
  refreshing: false,
  openFiles: [],
  fileStates: {},
  activeFilePath: null,
  fileSplit: null,
  lineLocation: null,
  dirtyPaths: {},
  externalEditorLaunches: {},
  clipboard: null,
  searchRoot: null,

  ...treeLoadingActions(set, get),
  ...treeGitActions(set, get),
  ...treeExpansionActions(set, get),
  ...treeRefreshActions(set, get),
  ...treeEditActions(set, get),
  ...openActions(set, get),
  ...externalEditorActions(set, get),
  ...documentActions(set, get),
  ...tabActions(set, get),
}));

useFilesStore.subscribe(persistTreeExpansion);

// WSL 插件(独立 bundle)经 window.__ccguiFiles 拿到中央编辑器的打开入口,
// 并注册远程读取器 —— 见 remote-files.ts。
installFilesBridge((path) => useFilesStore.getState().openFile(path));

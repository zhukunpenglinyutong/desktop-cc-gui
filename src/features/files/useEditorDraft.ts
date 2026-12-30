import { useCallback, useEffect, useRef, useState } from "react";
import type { TFunction } from "i18next";
import { useFilesStore } from "./store";
import { useTranslation } from "react-i18next";
import type { FileContent } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { registerShortcutHandler } from "@/features/shortcuts/runtime";

function saveErrorMessage(error: unknown, t: TFunction) {
  const message = errorText(error);
  const match = /^file_encoding_unrepresentable:(\d+):(.*)$/.exec(message);
  if (match) {
    const codePoint = match[2].codePointAt(0)?.toString(16).toUpperCase().padStart(4, "0") ?? "?";
    return t("files.encodingCannotRepresent", { line: match[1], character: match[2], codePoint });
  }
  return message.includes("file_encoding_unrepresentable")
    ? t("files.encodingCannotRepresentGeneric")
    : message;
}

function useSaveShortcut(
  save: () => Promise<void>,
  dirty: boolean,
  saving: boolean,
  isActiveTab: boolean,
  readOnly: boolean,
) {
  // Cmd/Ctrl+S saves from anywhere while this editor is mounted. The listener
  // subscribes once; refs keep it reading the latest save/dirty/saving so it
  // isn't re-attached on every keystroke. The refs sync after commit; the
  // only reader is the keydown handler, which always fires post-commit.
  const saveRef = useRef(save);
  const dirtyRef = useRef(dirty);
  const savingRef = useRef(saving);
  const activeRef = useRef(isActiveTab);
  useEffect(() => {
    saveRef.current = save;
    dirtyRef.current = dirty;
    savingRef.current = saving;
    activeRef.current = isActiveTab;
  });
  // Save key lives in the shortcut runtime (default ⌘S, configurable in
  // Settings → Shortcuts). Refs keep the handler reading the latest
  // save/dirty/saving so it isn't re-registered on every keystroke.
  useEffect(() => {
    if (readOnly) return;
    return registerShortcutHandler("saveFile", () => {
      if (!activeRef.current) return;
      if (dirtyRef.current && !savingRef.current) void saveRef.current();
    });
  }, [readOnly]);
}

export function useEditorDraft(path: string, content: FileContent, isActiveTab: boolean) {
  const { t } = useTranslation();
  const setFileDirty = useFilesStore((s) => s.setFileDirty);
  const saveFile = useFilesStore((s) => s.saveFile);
  const [draft, setDraft] = useState(content.text ?? "");
  const [savedText, setSavedText] = useState(content.text ?? "");
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  // Truncated files are partial; remote files are unwritable; decode failures
  // show replacement characters and must never be saved over the source bytes.
  const readOnly = content.truncated || content.readOnly === true || content.decodeError === true;
  const dirty = !readOnly && draft !== savedText;

  // Publish dirty state so the tab strip can dot the tab and confirm closes.
  useEffect(() => {
    setFileDirty(path, dirty);
    return () => setFileDirty(path, false);
  }, [dirty, path, setFileDirty]);

  const save = useCallback(async () => {
    // A rename keeps this component mounted. A receipt for the old path
    // cannot establish that the draft reached the renamed file.
    const owner = useFilesStore.getState().fileStates[path]?.editorId;
    const stillHere = () => useFilesStore.getState().fileStates[path]?.editorId === owner;
    setSaving(true);
    setSaveError(null);
    try {
      const committed = await saveFile(path, draft);
      if (!stillHere()) return;
      setSavedText(committed);
      setDraft((current) => current === draft ? committed : current);
    } catch (e) {
      if (stillHere()) setSaveError(saveErrorMessage(e, t));
    } finally {
      setSaving(false);
    }
  }, [path, draft, saveFile, t]);

  useSaveShortcut(save, dirty, saving, isActiveTab, readOnly);
  return { draft, setDraft, dirty, readOnly, saving, saveError, save };
}

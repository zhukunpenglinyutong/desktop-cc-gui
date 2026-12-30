import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Save from "lucide-react/dist/esm/icons/save";
import { Button } from "@/components/base/buttons/button";
import { Input } from "@/components/base/input/input";
import { Switch } from "@/components/base/switch/switch";
import {
  SettingsCard,
  SettingsRow,
  SettingsSectionLabel,
} from "@/components/application/settings/settings-rows";
import type { AppSettings } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { readEditorSettings } from "./settings-write";
import { saveAccessSettings, useAccessTask } from "./useWebAccessTask";

/** Shown as the draft when no proxy URL has been configured yet. */
export const DEFAULT_PROXY_URL = "http://127.0.0.1:7890";

function useProxySettings() {
  const { busy: saving, error, setError, run, mounted } = useAccessTask();
  const revision = useRef(0);
  const { t } = useTranslation();
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [enabledDraft, setEnabledDraft] = useState(false);
  const [urlDraft, setUrlDraft] = useState(DEFAULT_PROXY_URL);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void readEditorSettings()
      .then((s) => {
        if (cancelled) return;
        setSettings(s);
        setEnabledDraft(s.systemProxyEnabled ?? false);
        if (revision.current === 0) setUrlDraft(s.systemProxyUrl ?? DEFAULT_PROXY_URL);
      })
      .catch((e) => {
        if (!cancelled) setError(errorText(e));
      });
    return () => {
      cancelled = true;
    };
  }, [setError]);

  // Success notice auto-dismisses; errors stay until the next edit.
  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(null), 2600);
    return () => window.clearTimeout(timer);
  }, [notice]);

  const persistedEnabled = settings?.systemProxyEnabled ?? false;
  const persistedUrl = settings?.systemProxyUrl ?? DEFAULT_PROXY_URL;

  function persist(enabled: boolean, successMessage: string) {
    if (saving || !settings) return;
    const url = urlDraft.trim();
    if (enabled && !url) {
      setError(t("settings.proxyRequired"));
      return;
    }
    void run(async () => {
      const id = revision.current;
      setEnabledDraft(enabled);
      setNotice(null);
      try {
        const patch = { systemProxyEnabled: enabled, systemProxyUrl: url || null };
        const next = await saveAccessSettings(patch);
        if (!next || !mounted.current) return;
        setSettings(next);
        if (id === revision.current) setNotice(successMessage);
      } catch (reason) {
        if (mounted.current) {
          setEnabledDraft(persistedEnabled);
          if (id === revision.current) setUrlDraft(persistedUrl);
        }
        throw reason;
      }
    });
  }

  function onUrlChange(value: string) {
    revision.current++;
    setUrlDraft(value);
    setNotice(null);
    setError(null);
  }

  return {
    settings, saving, error, notice, enabledDraft, urlDraft, onUrlChange,
    dirty: persistedEnabled !== enabledDraft || persistedUrl !== urlDraft,
    onSave: () => persist(enabledDraft, t("settings.proxySaved")),
    onToggle: (enabled: boolean) =>
      persist(enabled, enabled ? t("settings.proxyEnabledSuccess") : t("settings.proxyDisabledSuccess")),
  };
}

/**
 * Network proxy page: master switch (persists immediately, applies to new
 * requests) plus the proxy URL (draft until 保存). The backend applies the
 * saved values to the app process env, so every engine/terminal spawned
 * afterwards inherits HTTP(S)_PROXY/ALL_PROXY; in-flight turns are untouched.
 */
export function ProxySection() {
  const { t } = useTranslation();
  const {
    settings, saving, error, notice, enabledDraft, urlDraft, dirty, onToggle, onSave, onUrlChange,
  } = useProxySettings();

  return (
    <div className="flex w-full flex-col gap-6">
      <div className="flex w-full flex-col gap-2">
        <SettingsSectionLabel>{t("settings.proxy")}</SettingsSectionLabel>
        <p className="px-3 text-body-2-regular text-text-secondary">
          {t("settings.proxyDesc")}
        </p>
        <SettingsCard>
          <SettingsRow
            anchor="proxyEnabled"
            label={t("settings.proxyEnabled")}
            description={t("settings.proxyEnabledDesc")}
          >
            <Switch
              size="sm"
              aria-label={t("settings.proxyEnabled")}
              isSelected={enabledDraft}
              isDisabled={!settings || saving}
              onChange={onToggle}
            />
          </SettingsRow>
          <SettingsRow anchor="proxyAddress" label={t("settings.proxyAddress")}>
            <Input
              aria-label={t("settings.proxyAddress")}
              size="small"
              className="w-64"
              value={urlDraft}
              placeholder={DEFAULT_PROXY_URL}
              onChange={onUrlChange}
            />
          </SettingsRow>
        </SettingsCard>
        <div className="flex items-center gap-3 px-3 pt-2">
          <Button
            size="small"
            leadingIcon={Save}
            disabled={!settings || saving || !dirty}
            onClick={onSave}
          >
            {t("settings.proxySave")}
          </Button>
          {notice && (
            <p className="text-body-2-regular text-state-success-text">
              {notice}
            </p>
          )}
        </div>
        {error && (
          <p role="alert" className="px-3 text-body-2-regular text-text-error-primary">
            {error}
          </p>
        )}
        <p className="px-3 text-body-2-regular text-text-tertiary">
          {t("settings.proxyHint")}
        </p>
      </div>
    </div>
  );
}

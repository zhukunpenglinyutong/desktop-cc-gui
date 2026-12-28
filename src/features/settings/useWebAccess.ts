import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useCopied } from "@/hooks/use-copied";
import { ipc, type WebAccessInfo } from "@/lib/ipc";
import { isWeb } from "@/lib/platform";
import { readStoredBool, writeStored } from "@/lib/storage";
import { errorText } from "@/lib/errors";
import { queueSettingsEdit, readEditorSettings } from "./settings-write";
import { saveAccessSettings, useAccessSnapshot, useAccessTask, usePageLifetime } from "./useWebAccessTask";
import { WEB_ACCESS_AUTO_START_KEY, WEB_ACCESS_SELECTED_IP_KEY } from "./web-access-keys";

/**
 * Set once the user has accepted the internet-exposure warning. Local to this
 * machine on purpose: the risk is about *this* desktop being reachable, and a
 * fresh install deserves to be told again.
 */
const WAN_RISK_ACK_KEY = "ccgui-next.webWanRiskAccepted";
/** Shortest accepted custom access token — generated tokens are 64 hex chars. */
const MIN_CUSTOM_TOKEN_LENGTH = 16;

function useAccessTabs() {
  const [pane, setPane] = useState<"lan" | "wan">("lan");
  /** The 外网访问 tab stays behind a one-time warning: everything it enables
   *  hands a remote browser the same reach the user has on this machine. A
   *  ref, not state: it is only read by the tab's click handler, so a state
   *  update would redraw the page for nothing — accepting already re-renders
   *  via setPane/setRiskPrompt. */
  const wanRiskAcceptedRef = useRef<boolean | null>(null);
  useEffect(() => {
    // Lazy init off the render path (react-doctor: no ref writes in render);
    // runs before any user interaction can read the click-handler-only value.
    if (wanRiskAcceptedRef.current === null) {
      wanRiskAcceptedRef.current = readStoredBool(WAN_RISK_ACK_KEY, false);
    }
  }, []);

  /** Which tab to reveal once the warning is accepted; null when no ask is
   *  pending. Kept separate from `pane` so declining leaves 内网访问 showing. */
  const [riskPrompt, setRiskPrompt] = useState<"wan" | null>(null);

  /** Accepting reveals the tab and is remembered, so the warning is a
   *  first-run gate rather than a toll on every visit. */
  const acceptWanRisk = useCallback(() => {
    wanRiskAcceptedRef.current = true;
    writeStored(WAN_RISK_ACK_KEY, "1");
    if (riskPrompt) setPane(riskPrompt);
    setRiskPrompt(null);
  }, [riskPrompt]);

  /** 内网访问 is upstream's LAN behaviour and needs no warning; the internet
   *  tab does, exactly once per machine. */
  const selectPane = useCallback((next: "lan" | "wan") => {
    if (next === "wan" && !wanRiskAcceptedRef.current) {
      setRiskPrompt("wan");
      return;
    }
    setPane(next);
  }, []);
  const dismissRiskPrompt = useCallback(() => setRiskPrompt(null), []);

  return { pane, selectPane, riskPrompt, acceptWanRisk, dismissRiskPrompt };
}

function useAccessAddress(info: WebAccessInfo | null) {
  const { copied, copy } = useCopied();
  const [selectedIp, setSelectedIp] = useState<string | null>(() => {
    try {
      return localStorage.getItem(WEB_ACCESS_SELECTED_IP_KEY);
    } catch {
      return null;
    }
  });

  const availableIps = useMemo(() => {
    if (!info) return [];
    const list =
      info.availableIps && info.availableIps.length > 0
        ? [...info.availableIps]
        : [{ ip: info.lanIp, label: info.lanIp }];
    if (!list.some((item) => item.ip === info.lanIp)) {
      list.unshift({ ip: info.lanIp, label: info.lanIp });
    }
    return list;
  }, [info]);

  const activeIp = useMemo(() => {
    if (!info) return "";
    if (selectedIp && availableIps.some((item) => item.ip === selectedIp)) {
      return selectedIp;
    }
    return info.lanIp;
  }, [info, selectedIp, availableIps]);

  const displayUrl = useMemo(() => {
    if (!info) return "";
    return `http://${activeIp}:${info.port}/?token=${info.token}`;
  }, [info, activeIp]);

  const copyUrl = useCallback(() => {
    if (!displayUrl) return;
    copy(displayUrl);
  }, [copy, displayUrl]);

  const handleIpChange = useCallback((key: unknown) => {
    if (key === null || key === undefined) return;
    const nextIp = String(key);
    setSelectedIp(nextIp);
    writeStored(WEB_ACCESS_SELECTED_IP_KEY, nextIp);
  }, []);

  return { copied, availableIps, activeIp, handleIpChange, displayUrl, copyUrl };
}

function useBridge(pane: "lan" | "wan") {
  const status = useAccessSnapshot<WebAccessInfo | null>(null, ipc.webAccessStatus);
  const { busy, mounted, error, run } = useAccessTask();
  // Leaving LAN cancels the second half of a restart. Returning to LAN
  // before stop resolves must never reactivate that pending command.
  const generation = useRef(0);
  useLayoutEffect(() => {
    generation.current++;
  }, [pane]);

  const change = (command: "start" | "stop" | "restart") => run(async () => {
    if (pane !== "lan" || isWeb) return;
    const id = generation.current;
    if (command !== "start") {
      await ipc.webAccessStop();
      status.publish(null);
    }
    if (command !== "stop" && mounted.current && id === generation.current) {
      status.publish(await ipc.webAccessStart());
    }
  });
  return {
    info: status.value,
    refreshInfo: status.refresh,
    busy,
    error: error ?? status.error,
    start: () => change("start"),
    stop: () => change("stop"),
    restart: () => change("restart"),
  };
}

/** Preserve edits made before the initial settings read completes. */
function useAccessDrafts() {
  const mounted = usePageLifetime();
  const edited = useRef({ autoStart: false, port: false, token: false });
  const [error, setError] = useState<string | null>(null);
  const [autoStart, setAutoStart] = useState(() =>
    readStoredBool(WEB_ACCESS_AUTO_START_KEY, false),
  );

  const [configuredPort, setConfiguredPort] = useState<number | null>(null);
  const [portDraft, setPort] = useState("");
  const [configuredToken, setConfiguredToken] = useState<string | null>(null);
  const [tokenDraft, setToken] = useState<string | null>(null);

  function rememberAutoStart(enabled: boolean) {
    writeStored(WEB_ACCESS_AUTO_START_KEY, enabled ? "1" : "0");
    if (mounted.current) setAutoStart(enabled);
  }

  useEffect(() => {
    if (isWeb) return;
    let current = true;
    void readEditorSettings().then((settings) => {
      if (!current) return;
      const { webAccessAutoStart, webAccessPort, webAccessToken } = settings;
      if (!edited.current.autoStart && typeof webAccessAutoStart === "boolean") {
        rememberAutoStart(webAccessAutoStart);
      }
      if (!edited.current.port) {
        const port = webAccessPort && webAccessPort > 0 ? webAccessPort : null;
        setConfiguredPort(port);
        setPort(port ? String(port) : "");
      }
      if (!edited.current.token && webAccessToken) {
        setConfiguredToken(webAccessToken);
        setToken(webAccessToken);
      }
    }).catch((reason) => {
      if (current) setError(errorText(reason));
    });
    return () => { current = false; };
  }, []);

  return {
    mounted, edited, error, setError, autoStart, rememberAutoStart,
    portDraft, setPort, configuredPort, setConfiguredPort,
    tokenDraft, setToken, configuredToken, setConfiguredToken,
  };
}

function useBridgeSettings(info: WebAccessInfo | null) {
  const { t } = useTranslation();
  const state = useAccessDrafts();
  const { configuredToken, configuredPort, mounted, edited, setError } = state;
  const [pending, setPending] = useState(0);
  const [rotatingToken, setRotatingToken] = useState(false);

  async function commit(action: () => Promise<void>) {
    if (isWeb || !mounted.current) return;
    setPending((count) => count + 1);
    setError(null);
    try {
      await action();
    } catch (reason) {
      if (mounted.current) setError(errorText(reason));
    } finally {
      if (mounted.current) setPending((count) => count - 1);
    }
  }

  const handleAutoStartChange = (enabled: boolean) => commit(async () => {
    edited.current.autoStart = true;
    const saved = await saveAccessSettings({ webAccessAutoStart: enabled });
    if (saved) state.rememberAutoStart(enabled);
  });

  function setPortDraft(value: string) {
    edited.current.port = true;
    state.setPort(value);
  }

  function savePort(value: string) {
    // Empty or 0 means auto-assign. Never clamp 0 to privileged port 1.
    const parsed = parseInt(value.trim(), 10);
    const next = parsed ? Math.min(65535, parsed) : null;
    setPortDraft(next ? String(next) : "");
    return commit(async () => {
      const saved = await saveAccessSettings({ webAccessPort: next });
      if (saved && mounted.current) state.setConfiguredPort(next);
    });
  }

  function setTokenDraft(value: string) {
    edited.current.token = true;
    state.setToken(value);
  }

  function commitToken() {
    const trimmed = state.tokenDraft?.trim();
    if (!trimmed) return setTokenDraft(configuredToken ?? info?.token ?? "");
    if (trimmed.length < MIN_CUSTOM_TOKEN_LENGTH) {
      setError(t("settings.webAccessTokenTooShort", { min: MIN_CUSTOM_TOKEN_LENGTH }));
      return;
    }
    setTokenDraft(trimmed);
    return commit(async () => {
      const saved = await saveAccessSettings({ webAccessToken: trimmed });
      if (saved && mounted.current) state.setConfiguredToken(trimmed);
    });
  }

  const rotateToken = () => commit(async () => {
    edited.current.token = true;
    setRotatingToken(true);
    try {
      const token = await queueSettingsEdit(() => ipc.webAccessRotateToken());
      if (token && mounted.current) {
        state.setConfiguredToken(token);
        setTokenDraft(token);
      }
    } finally {
      if (mounted.current) setRotatingToken(false);
    }
  });

  const needsRestart = useMemo(() => {
    if (!info) return false;
    if (configuredPort !== null && configuredPort !== info.port) return true;
    if (configuredToken !== null && configuredToken !== info.token) return true;
    return false;
  }, [info, configuredPort, configuredToken]);

  return {
    error: state.error, saving: pending > 0, autoStart: state.autoStart, handleAutoStartChange,
    portDraft: state.portDraft, setPortDraft, commitPort: () => savePort(state.portDraft),
    resetPort: () => savePort(""), tokenDraft: state.tokenDraft ?? info?.token ?? "",
    setTokenDraft, commitToken, rotateToken, rotatingToken, needsRestart,
  };
}

export function useWebAccess() {
  const tabs = useAccessTabs();
  const bridge = useBridge(tabs.pane);
  const address = useAccessAddress(bridge.info);
  const settings = useBridgeSettings(bridge.info);
  return {
    ...tabs, ...bridge, ...address, ...settings,
    error: settings.error ?? bridge.error,
    busy: bridge.busy || settings.saving,
  };
}

export const APP_SETTINGS_CHANGED_EVENT = "ccgui:app-settings-changed";

/** Web bridge only: a socket reopened after a disconnect. Settings and other
 * desktop-owned state may have changed while this client was offline. */
export const WEB_BRIDGE_RECONNECTED_EVENT = "ccgui:web-bridge-reconnected";

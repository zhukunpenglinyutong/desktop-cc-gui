use super::Route::Status;
use super::*;

#[derive(Deserialize)]
struct DeviceIdArgs {
    id: String,
}

#[derive(Deserialize)]
struct DiagnosticsEnabledArgs {
    enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    AppMetrics,
    PerformanceDiagnostics,
    PerformanceDiagnosticsEnabled,
    PerformanceDiagnosticsSetEnabled,
    WebAccessStatus,
    WebRelayStatus,
    WebDevices,
    WebDeviceRevoke,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("app_metrics", Status(Action::AppMetrics)),
    (
        "performance_diagnostics",
        Status(Action::PerformanceDiagnostics),
    ),
    (
        "performance_diagnostics_enabled",
        Status(Action::PerformanceDiagnosticsEnabled),
    ),
    (
        "performance_diagnostics_set_enabled",
        Status(Action::PerformanceDiagnosticsSetEnabled),
    ),
    ("web_access_status", Status(Action::WebAccessStatus)),
    ("web_relay_status", Status(Action::WebRelayStatus)),
    ("web_devices", Status(Action::WebDevices)),
    ("web_device_revoke", Status(Action::WebDeviceRevoke)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // metrics
        Action::AppMetrics => ser(crate::metrics::app_metrics(app.state())),
        Action::PerformanceDiagnostics => ser(crate::metrics::performance_diagnostics(app.state())),
        Action::PerformanceDiagnosticsEnabled => {
            ser(crate::metrics::performance_diagnostics_enabled(app.state()))
        }
        Action::PerformanceDiagnosticsSetEnabled => {
            let args: DiagnosticsEnabledArgs = parse_args(&raw)?;
            ser(crate::metrics::performance_diagnostics_set_enabled(
                args.enabled,
                app.state(),
                app.state(),
            ))
        }
        // web access: phones may read status. Starting, stopping and pointing
        // the bridge or relay, unattended autostart, worker deploys and device
        // approval are refused before lookup (desktop_only_refusal).
        Action::WebAccessStatus => ser(Ok(web_access_status(app.clone()))),
        Action::WebRelayStatus => ser(Ok(crate::relay::web_relay_status(app.clone()))),
        Action::WebDevices => ser(web_devices(app.clone())),
        // Revoking only narrows access, so a phone may still do it.
        Action::WebDeviceRevoke => {
            let a: DeviceIdArgs = parse_args(&raw)?;
            ser(web_device_revoke(app.clone(), a.id).await)
        }
    }
}

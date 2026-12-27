use super::*;

#[derive(Deserialize)]
struct DeviceIdArgs {
    id: String,
}

#[derive(Deserialize)]
struct DiagnosticsEnabledArgs {
    enabled: bool,
}

routes! {
    Status(app) async;

    // metrics
    app_metrics => ser(crate::metrics::app_metrics(app.state())),
    performance_diagnostics => ser(crate::metrics::performance_diagnostics(app.state())),
    performance_diagnostics_enabled =>
        ser(crate::metrics::performance_diagnostics_enabled(app.state())),
    performance_diagnostics_set_enabled(args: DiagnosticsEnabledArgs) =>
        ser(crate::metrics::performance_diagnostics_set_enabled(
            args.enabled,
            app.state(),
            app.state(),
        )),
    // web access: phones may read status. Starting, stopping and pointing
    // the bridge or relay, unattended autostart, worker deploys and device
    // approval are refused before lookup (desktop_only_refusal).
    web_access_status => ser(Ok(web_access_status(app.clone()))),
    web_relay_status => ser(Ok(crate::relay::web_relay_status(app.clone()))),
    web_devices => ser(web_devices(app.clone())),
    // Revoking only narrows access, so a phone may still do it.
    web_device_revoke(a: DeviceIdArgs) => ser(web_device_revoke(app.clone(), a.id).await),
}

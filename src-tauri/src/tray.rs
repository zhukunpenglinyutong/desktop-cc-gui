//! Windows and Linux tray. Native callbacks survive a main webview reload.
//! The main UI supplies the translated menu labels at startup and on language changes.

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Runtime};

const TRAY_ID: &str = "ccgui-main";
const SHOW: &str = "ccgui-show-main";
const QUIT: &str = "ccgui-quit";

struct TrayMenu {
    show: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

pub(super) fn available<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.tray_by_id(TRAY_ID).is_some()
}

fn handle_menu<R: Runtime>(app: &AppHandle<R>, id: &str) {
    match id {
        SHOW => {
            crate::single_instance::show_main_window(app);
        }
        QUIT => crate::quit_guard::request_confirmation(app),
        _ => {} // Tauri also dispatches unrelated menu events here.
    }
}

#[tauri::command]
pub(super) fn configure_main_tray(
    webview: tauri::Webview,
    show_label: String,
    quit_label: String,
) -> Result<(), String> {
    if webview.label() != "main" {
        return Err("only the main webview can configure the tray".into());
    }
    let app = webview.app_handle();
    if let Some(menu) = app.try_state::<TrayMenu>() {
        return menu
            .show
            .set_text(show_label)
            .and_then(|_| menu.quit.set_text(quit_label))
            .map_err(|e| e.to_string());
    }

    let icon = app
        .default_window_icon()
        .ok_or("missing application icon")?;
    let show =
        MenuItem::with_id(app, SHOW, show_label, true, None::<&str>).map_err(|e| e.to_string())?;
    let quit =
        MenuItem::with_id(app, QUIT, quit_label, true, None::<&str>).map_err(|e| e.to_string())?;
    let menu = Menu::with_items(app, &[&show, &quit]).map_err(|e| e.to_string())?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon.clone())
        .tooltip("CC GUI")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| handle_menu(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                crate::single_instance::show_main_window(tray.app_handle());
            }
        })
        .build(app)
        .map_err(|e| e.to_string())?;
    app.manage(TrayMenu { show, quit });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use tauri::Listener;

    #[test]
    fn only_the_tray_quit_item_requests_confirmation_and_never_destroys_main() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let (sent, received) = mpsc::channel();
        window.listen("app://exit-requested", move |_| sent.send(()).unwrap());
        assert!(!available(app.handle()), "no tray has been registered");
        handle_menu(app.handle(), SHOW);
        handle_menu(app.handle(), "unrelated");
        assert!(received.try_recv().is_err());
        handle_menu(app.handle(), QUIT);
        assert!(received.try_recv().is_ok());
        assert!(app.get_webview_window("main").is_some());
    }
}

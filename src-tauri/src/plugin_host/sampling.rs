#[cfg(any(test, windows))]
use super::{PluginWechatWindow, PluginWindowBounds};

#[cfg(any(test, not(windows)))]
pub(super) fn unsupported_platform_error() -> String {
    "Unsupported: WeChat window sampling is available only on Windows".to_string()
}

#[cfg(any(test, windows))]
pub(super) fn select_wechat_candidate(
    candidates: impl IntoIterator<Item = (String, PluginWindowBounds)>,
) -> Result<PluginWechatWindow, String> {
    candidates
        .into_iter()
        .filter_map(|(executable, bounds)| {
            let name = std::path::Path::new(&executable)
                .file_name()
                .and_then(|value| value.to_str())?;
            // Report the canonical casing: the SDK types this field as the
            // literal union "Weixin.exe" | "WeChat.exe", while the on-disk
            // name may differ in case.
            let canonical = if name.eq_ignore_ascii_case("Weixin.exe") {
                "Weixin.exe"
            } else if name.eq_ignore_ascii_case("WeChat.exe") {
                "WeChat.exe"
            } else {
                return None;
            };
            if bounds.width >= 480 && bounds.height >= 360 {
                Some(PluginWechatWindow {
                    bounds,
                    executable: canonical.to_string(),
                })
            } else {
                None
            }
        })
        // Weixin can expose hidden helper/tool windows under the same process.
        // The largest reasonable visible top-level rectangle is the main UI.
        .max_by_key(|candidate| {
            u64::from(candidate.bounds.width) * u64::from(candidate.bounds.height)
        })
        .ok_or_else(|| {
            "NotFound: no visible Weixin.exe or WeChat.exe main window was found".to_string()
        })
}

#[cfg(windows)]
pub(super) fn sample_wechat_window_native() -> Result<PluginWechatWindow, String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    };

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return true.into();
            }
            let candidates = &mut *(lparam.0 as *mut Vec<(String, PluginWindowBounds)>);
            let mut process_id = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut process_id));
            if process_id == 0 {
                return true.into();
            }
            let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id)
            else {
                return true.into();
            };
            let mut buffer = vec![0u16; 32_768];
            let mut length = buffer.len() as u32;
            let image = if QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            )
            .is_ok()
            {
                Some(String::from_utf16_lossy(&buffer[..length as usize]))
            } else {
                None
            };
            let _ = CloseHandle(process);
            let Some(image) = image else {
                return true.into();
            };
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok()
                && rect.right > rect.left
                && rect.bottom > rect.top
            {
                candidates.push((
                    image,
                    PluginWindowBounds {
                        x: rect.left,
                        y: rect.top,
                        width: (rect.right - rect.left) as u32,
                        height: (rect.bottom - rect.top) as u32,
                    },
                ));
            }
            true.into()
        }
    }

    let mut candidates = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM((&mut candidates as *mut Vec<(String, PluginWindowBounds)>) as isize),
        )
        .map_err(|error| format!("failed to enumerate desktop windows: {error}"))?;
    }
    select_wechat_candidate(candidates)
}

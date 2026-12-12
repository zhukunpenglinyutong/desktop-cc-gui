//! pnpm bench:chat:native [plain|formatted|rich|rich50|rich100|code50|code100|grow50|grow100] ...
//! Use the platform WebView with an empty test context. Do not initialize the
//! app's data home, engine, plugins, session index or IPC command handlers.
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    collections::HashMap,
    fs, io,
    path::Path,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tauri::{
    utils::assets::{AssetKey, AssetsIter, CspHash},
    webview::NewWindowResponse,
    Manager, WebviewUrl, WebviewWindowBuilder, Wry,
};

const PAGE: &str = "tests/browser/chat-stress.html";

// Only expose the fixture and its flat Vite asset directory. No arbitrary
// filesystem lookups based on URLs from the WebView.
struct ReplayAssets(HashMap<String, Vec<u8>>);

impl ReplayAssets {
    fn load(root: &Path) -> io::Result<Self> {
        let mut files = HashMap::from([(format!("/{PAGE}"), fs::read(root.join(PAGE))?)]);
        for entry in fs::read_dir(root.join("assets"))? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let name = entry.file_name();
                files.insert(
                    format!("/assets/{}", name.to_string_lossy()),
                    fs::read(entry.path())?,
                );
            }
        }
        Ok(Self(files))
    }
}

impl tauri::Assets<Wry> for ReplayAssets {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        self.0
            .get(key.as_ref())
            .map(|bytes| Cow::Borrowed(bytes.as_slice()))
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(
            self.0
                .iter()
                .map(|(name, data)| (Cow::Borrowed(name.as_str()), Cow::Borrowed(data.as_slice()))),
        )
    }

    fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

// Only the current process. WebKit may host content in a separate XPC service.
#[cfg(unix)]
fn host_cpu_seconds() -> Option<f64> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime writes one timespec on success.
    let time = unsafe {
        if libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, time.as_mut_ptr()) != 0 {
            return None;
        }
        time.assume_init()
    };
    Some(time.tv_sec as f64 + time.tv_nsec as f64 / 1e9)
}

#[cfg(not(unix))]
fn host_cpu_seconds() -> Option<f64> {
    None
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let root = args.next().ok_or("missing Vite replay directory")?;
    let mode = args
        .next()
        .ok_or("missing replay mode")?
        .into_string()
        .map_err(|_| "invalid mode")?;
    if !matches!(
        mode.as_str(),
        "plain"
            | "formatted"
            | "rich"
            | "rich50"
            | "rich100"
            | "code50"
            | "code100"
            | "grow50"
            | "grow100"
    ) {
        return Err("unknown chat replay mode".into());
    }
    let mut context = tauri::test::mock_context(ReplayAssets::load(Path::new(&root))?);
    context.config_mut().identifier = "com.ccgui.chat-replay".into();
    context.config_mut().app.security.csp = Some(tauri::utils::config::Csp::Policy(
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:".into(),
    ));
    let result = Arc::new(OnceLock::new());
    let report = result.clone();
    let path = format!("{PAGE}?native&{mode}");
    let origin = if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    let expected_url = format!("{origin}/{path}");
    let app = tauri::Builder::default()
        .setup(move |app| {
            let started = OnceLock::new();
            WebviewWindowBuilder::new(app, "replay", WebviewUrl::App(path.into()))
                .title("CC GUI · Chat replay")
                .inner_size(1024.0, 760.0)
                .incognito(true)
                .disable_drag_drop_handler()
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .on_navigation(move |url| url.as_str() == expected_url)
                // Two title changes carry only synthetic benchmark data. This
                // keeps both the test and production IPC surfaces unchanged.
                .on_document_title_changed(move |window, title| {
                    if title == "replay-start" {
                        let _ = started.set((Instant::now(), host_cpu_seconds()));
                    } else if let Some(data) = title.strip_prefix("replay-end:") {
                        let timing = started.get().map(|&(start, cpu)| {
                            (
                                start.elapsed().as_secs_f64(),
                                cpu.zip(host_cpu_seconds()).map(|(a, b)| b - a),
                            )
                        });
                        let _ = report.set((data.to_owned(), timing));
                        window.app_handle().exit(0);
                    }
                })
                .build()?;
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(30));
                eprintln!("Replay timed out. Keep the test window visible.");
                handle.exit(1);
            });
            Ok(())
        })
        .build(context)?;
    let code = app.run_return(|_, _| {});
    if code != 0 {
        return Err("replay interrupted".into());
    }
    let (data, timing) = result
        .get()
        .ok_or("replay closed before reporting a result")?;
    let mut row: Value = serde_json::from_str(data)?;
    if !row.is_object() {
        return Err("invalid replay result".into());
    }
    row["mode"] = json!(mode);
    if let Some((wall, cpu)) = *timing {
        row["hostWallMs"] = json!((wall * 1000.0).round());
        row["hostCpuMs"] = json!(cpu.map(|s| (s * 10000.0).round() / 10.0));
        row["hostCpuPct"] = json!(cpu.map(|s| (s * 10000.0 / wall).round() / 100.0));
    } else if row["status"] == "PASS" {
        return Err("missing replay start".into());
    }
    println!("{row}");
    if row["status"] != "PASS" {
        return Err("replay did not pass".into());
    }
    Ok(())
}

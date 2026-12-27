//! A Windows file URI in a chat is data, never a WebView or OS URL.
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
};

use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetDriveTypeW, GetFinalPathNameByHandleW, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
        },
    },
};

const UNAVAILABLE: &str = "File is unavailable in this local conversation workspace";

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn allowed_segment(s: &str) -> bool {
    if s.is_empty()
        || s.ends_with(['.', ' '])
        || s.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '"' | '<' | '>' | '|' | '?' | '*')
        })
    {
        return false;
    }
    let upper = s.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("").trim_end();
    let numbered_device = ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|number| {
            (number.len() == 1 && number.as_bytes()[0].is_ascii_digit())
                || matches!(number, "¹" | "²" | "³")
        })
    });
    !numbered_device
        && !matches!(
            stem,
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
        )
        && !matches!(
            upper.as_str(),
            ".GIT"
                | ".SSH"
                | ".AWS"
                | ".GNUPG"
                | ".CCGUI"
                | ".CCGUI-NEXT"
                | ".CODEX"
                | ".CLAUDE"
                | ".ENV"
        )
        && !upper.starts_with(".ENV.")
        && ![".PEM", ".KEY", ".P12", ".PFX"]
            .iter()
            .any(|extension| upper.ends_with(extension))
}

/// Deliberately no authority, other URL scheme, backslash/stream or escaped
/// separator. Decode each path component exactly once, before policy checks.
fn parse_local_uri(uri: &str) -> Option<PathBuf> {
    if uri.len() > 8192 || !uri.get(..8)?.eq_ignore_ascii_case("file:///") {
        return None;
    }
    let rest = uri.get(8..)?;
    let path = if let Some((path, fragment)) = rest.split_once('#') {
        // A source-location hint is harmless; it is not part of the path.
        let line = fragment
            .strip_prefix('L')
            .or_else(|| fragment.strip_prefix('l'))?;
        if !line.as_bytes().first()?.is_ascii_digit()
            || !line
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'C' | b'c' | b'L' | b'l' | b'-'))
        {
            return None;
        }
        path
    } else {
        rest
    };
    if path.contains('?') {
        return None;
    }
    let [drive, b':', b'/', ..] = path.as_bytes() else {
        return None;
    };
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let mut result = PathBuf::from(format!("{}:\\", drive.to_ascii_uppercase() as char));
    for segment in path.get(3..)?.split('/') {
        let mut bytes = Vec::new();
        let mut input = segment.bytes();
        while let Some(b) = input.next() {
            bytes.push(if b == b'%' {
                hex(input.next()?)? * 16 + hex(input.next()?)?
            } else {
                b
            });
        }
        let segment = std::str::from_utf8(&bytes).ok()?;
        if !allowed_segment(segment) {
            return None;
        }
        result.push(segment);
    }
    Some(result)
}

/// Reject shares, device namespaces and mapped network drives before probes.
fn is_local_disk(path: &Path) -> bool {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        return false;
    };
    if !matches!(parts.next(), Some(Component::RootDir)) {
        return false;
    }
    let root: Vec<u16> = OsStr::new(&format!("{}:\\", drive as char))
        .encode_wide()
        .chain([0])
        .collect();
    // DRIVE_REMOVABLE and DRIVE_FIXED only, not DRIVE_REMOTE.
    matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3)
}

/// No symlink, junction, or other reparse point is followed for chat links.
fn no_reparse(path: &Path, directory: bool) -> Option<()> {
    let mut prefix = PathBuf::new();
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        prefix.push(part.as_os_str());
        if let Component::Normal(name) = part {
            if !allowed_segment(name.to_str()?) {
                return None;
            }
            let meta = std::fs::symlink_metadata(&prefix).ok()?;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                || if directory || parts.peek().is_some() {
                    !meta.is_dir()
                } else {
                    !meta.is_file()
                }
            {
                return None;
            }
        }
    }
    Some(())
}

fn under_ascii(path: &Path, root: &Path) -> bool {
    let mut requested = path.components();
    root.components().all(|part| {
        requested
            .next()
            .is_some_and(|entry| entry.as_os_str().eq_ignore_ascii_case(part.as_os_str()))
    })
}

fn checked_handle(path: &Path, workspace: &Path) -> Option<(PathBuf, File)> {
    if !under_ascii(path, workspace) || !is_local_disk(path) || !is_local_disk(workspace) {
        return None;
    }
    no_reparse(workspace, true)?;
    let workspace = super::strip_verbatim_prefix(std::fs::canonicalize(workspace).ok()?);
    no_reparse(path, false)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return None;
    }
    let mut name = vec![0_u16; 32_768];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut name,
            FILE_NAME_NORMALIZED,
        )
    } as usize;
    if len == 0 || len >= name.len() {
        return None;
    }
    let actual = super::strip_verbatim_prefix(PathBuf::from(OsString::from_wide(&name[..len])));
    // Check the actual open handle before reading bytes. Compare final paths
    // exactly: a case-sensitive Windows directory can have Foo and foo.
    if actual == workspace || !actual.starts_with(&workspace) || !is_local_disk(&actual) {
        return None;
    }
    if [crate::paths::app_home(), crate::engine::codex_home()]
        .iter()
        .any(|private| !private.as_os_str().is_empty() && under_ascii(&actual, private))
        || actual.components().any(|part| match part {
            Component::Normal(s) => s.to_str().is_none_or(|s| !allowed_segment(s)),
            _ => false,
        })
    {
        return None;
    }
    Some((actual, file))
}

pub(super) fn read_document(
    db: &crate::db::Db,
    engine: &str,
    session: &str,
    expected_workspace: &str,
    uri: &str,
) -> Result<super::ChatFileDocument, String> {
    let unavailable = || UNAVAILABLE.to_string();
    let target = parse_local_uri(uri).ok_or_else(unavailable)?;
    // Bind to the registered workspace of the displayed native session.
    // The caller cannot substitute a different root or grant a new one.
    let workspace = db
        .read()
        .query_row(
            "SELECT w.path, w.meta FROM sessions s JOIN workspaces w ON w.path = s.workspace_path
         WHERE s.engine = ?1 AND s.session_id = ?2 AND w.path = ?3",
            [engine, session, expected_workspace],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .map_err(|_| unavailable())?;
    if crate::db::remote_workspace_meta(workspace.1.as_deref()) {
        return Err(unavailable());
    }
    let (actual, file) =
        checked_handle(&target, Path::new(&workspace.0)).ok_or_else(unavailable)?;
    let content = super::read_open_file(file, &actual, None).map_err(|_| unavailable())?;
    if content.kind == "binary" {
        return Err(unavailable());
    }
    Ok(super::ChatFileDocument {
        path: actual.to_string_lossy().to_string(),
        content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static INDEX: AtomicUsize = AtomicUsize::new(0);
            let parent = std::env::temp_dir().canonicalize().unwrap();
            let path = parent.join(format!(
                "ccgui-chat-link-test-{}-{}-{}",
                std::process::id(),
                INDEX.fetch_add(1, Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&path).unwrap();
            // Use a normal absolute drive spelling in the test URI.
            Self(super::super::strip_verbatim_prefix(path))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // This fresh directory holds only this test's own fixtures.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn accepts_only_local_drive_uris_and_decodes_utf8_once() {
        let raw = parse_local_uri("file:///D:/demo/报告.md").unwrap();
        assert_eq!(raw, PathBuf::from(r"D:\demo\报告.md"));
        assert_eq!(
            parse_local_uri("FILE:///d:/demo/%E6%8A%A5%E5%91%8A.md#L12"),
            Some(raw)
        );
        assert_eq!(
            parse_local_uri("file:///D:/demo/one%20file.md"),
            Some(PathBuf::from(r"D:\demo\one file.md"))
        );
        for input in [
            "https://example.invalid/demo.md",
            "file://example.invalid/demo.md",
            "file:///demo.md",
            "file:///D:/demo/dir/",
            "file:///D:/demo/..",
            "file:///D:/demo/NUL",
            "file:///D:/demo/a.md?extra",
            "file:///D:/demo/%ZZ.md",
        ] {
            assert!(
                parse_local_uri(input).is_none(),
                "unexpectedly accepted {input}"
            );
        }
    }

    #[test]
    fn scopes_a_read_to_the_registered_local_conversation() {
        let sample = Scratch::new();
        let db_path = sample.path().join("synthetic.db");
        let db = crate::db::Db::open_at(&db_path).unwrap();
        let conn = rusqlite::Connection::open(db_path).unwrap();
        let workspace = sample.path().join("first");
        let second = sample.path().join("second");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&second).unwrap();
        let target = workspace.join("说明.md");
        std::fs::write(&target, "local fixture").unwrap();
        let ws = workspace.to_str().unwrap();
        let other = second.to_str().unwrap();
        for (id, dir) in [("first", ws), ("second", other)] {
            conn.execute(
                "INSERT INTO workspaces(id, path, name) VALUES (?1, ?2, ?1)",
                [id, dir],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (engine,session_id,workspace_path,file_path,file_size,file_mtime_ms)
                 VALUES ('codex',?1,?2,'',0,0)",
                [id, dir],
            ).unwrap();
        }
        let uri = format!(
            "file:///{}",
            target
                .to_str()
                .unwrap()
                .replace('\\', "/")
                .replace(' ', "%20")
        );
        let document = read_document(&db, "codex", "first", ws, &uri).unwrap();
        assert_eq!(document.content.text.as_deref(), Some("local fixture"));
        assert!(read_document(&db, "codex", "second", ws, &uri).is_err());
        assert!(read_document(&db, "codex", "second", other, &uri).is_err());
        assert!(read_document(&db, "codex", "unregistered", ws, &uri).is_err());
    }

    #[test]
    fn only_opens_a_regular_file_in_the_workspace() {
        let sample = Scratch::new();
        let workspace = sample.path().join("work");
        std::fs::create_dir(&workspace).unwrap();
        let inside = workspace.join("报告.md");
        let outside = sample.path().join("other.md");
        std::fs::write(&inside, "hello").unwrap();
        std::fs::write(&outside, "outside").unwrap();
        assert!(checked_handle(&inside, &workspace).is_some());
        assert!(checked_handle(&outside, &workspace).is_none());
        assert!(checked_handle(&workspace, &workspace).is_none());
    }
}

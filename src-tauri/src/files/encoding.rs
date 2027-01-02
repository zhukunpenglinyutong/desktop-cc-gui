use super::{ensure_allowed, FileContent, MAX_IMAGE_BYTES, MAX_READ_BYTES};
use base64::Engine as _;
use encoding_rs::GBK;
use std::path::Path;

#[derive(Clone, Copy)]
enum TextEncoding {
    Utf8,
    Gbk,
}

impl TextEncoding {
    fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "utf-8" | "utf8" => Some(Self::Utf8),
            "gbk" | "gb2312" => Some(Self::Gbk),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Gbk => "gbk",
        }
    }
}

/// `complete` is false when the read was capped, so a character split by the
/// cap is left out instead of being reported as a decode error.
fn decode_text(
    bytes: &[u8],
    requested: Option<&str>,
    complete: bool,
) -> Result<(String, TextEncoding, bool, bool, &'static str), String> {
    let has_utf8_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    let encoding = match requested {
        Some(name) => TextEncoding::from_name(name)
            .ok_or_else(|| format!("unsupported text encoding: {name}"))?,
        None if has_utf8_bom || std::str::from_utf8(bytes).is_ok() => TextEncoding::Utf8,
        None => TextEncoding::Gbk,
    };
    let payload = if has_utf8_bom && matches!(encoding, TextEncoding::Utf8) {
        &bytes[3..]
    } else {
        bytes
    };
    let (text, decode_error) = match encoding {
        TextEncoding::Utf8 => match std::str::from_utf8(payload) {
            Ok(text) => (text.to_string(), false),
            Err(_) => (String::from_utf8_lossy(payload).into_owned(), true),
        },
        TextEncoding::Gbk => {
            let mut decoder = GBK.new_decoder_without_bom_handling();
            let capacity = decoder
                .max_utf8_buffer_length(payload.len())
                .ok_or_else(|| "text too large to decode".to_string())?;
            let mut text = String::with_capacity(capacity);
            let (_, _, had_errors) = decoder.decode_to_string(payload, &mut text, complete);
            // GB18030 four-byte sequences, A2E3 and A3A0 decode cleanly but are
            // written back as other bytes, so saving would alter untouched text.
            let changes_on_save =
                complete && !had_errors && GBK.encode(&text).0.as_ref() != payload;
            (text, had_errors || changes_on_save)
        }
    };
    let line_ending = detect_line_ending(&text);
    Ok((
        text,
        encoding,
        has_utf8_bom && matches!(encoding, TextEncoding::Utf8),
        decode_error,
        line_ending,
    ))
}

fn detect_line_ending(text: &str) -> &'static str {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count().saturating_sub(crlf);
    let cr = text.matches('\r').count().saturating_sub(crlf);
    if crlf >= lf && crlf >= cr && crlf > 0 {
        "crlf"
    } else if cr > lf {
        "cr"
    } else {
        "lf"
    }
}

pub(super) fn encode_text(
    text: &str,
    encoding: &str,
    bom: bool,
    line_ending: Option<&str>,
) -> Result<Vec<u8>, String> {
    let encoding = TextEncoding::from_name(encoding)
        .ok_or_else(|| format!("unsupported text encoding: {encoding}"))?;
    let text = if let Some(line_ending) = line_ending {
        let line_ending = match line_ending {
            "lf" => "\n",
            "crlf" => "\r\n",
            "cr" => "\r",
            other => return Err(format!("unsupported line ending: {other}")),
        };
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        if line_ending == "\n" {
            normalized
        } else {
            normalized.replace('\n', line_ending)
        }
    } else {
        text.to_string()
    };
    let mut bytes = match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Gbk => {
            let (encoded, _, had_errors) = GBK.encode(&text);
            if had_errors {
                let mut line = 1;
                let mut previous = '\0';
                let character = text.chars().find(|&character| {
                    // CRLF, CR and LF each end one line.
                    if character == '\r' || (character == '\n' && previous != '\r') {
                        line += 1;
                    }
                    previous = character;
                    let mut buffer = [0; 4];
                    GBK.encode(character.encode_utf8(&mut buffer)).2
                });
                let character = character.unwrap_or('\u{FFFD}');
                return Err(format!("file_encoding_unrepresentable:{line}:{character}"));
            }
            encoded.into_owned()
        }
    };
    if bom && matches!(encoding, TextEncoding::Utf8) {
        bytes.splice(0..0, [0xEF, 0xBB, 0xBF]);
    }
    Ok(bytes)
}

/// The editor's byte/encoding policy also applies to symbol lookup. Avoid
/// allocating a second buffer for every UTF-8 file that doesn't match.
pub(super) fn source_text(bytes: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
    if bytes.contains(&0) {
        return None;
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(text.strip_prefix('\u{feff}').unwrap_or(text).into());
    }
    let (text, _, _, error, _) = decode_text(bytes, None, true).ok()?;
    (!error).then_some(text.into())
}

pub(crate) fn is_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico"
    )
}

pub(crate) fn image_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => "image/png",
    }
}

/// Sync body of `read_file`; the command wrapper runs it off the main
/// thread via spawn_blocking (a 1MB read must not stall IPC).
pub(super) fn read_file_blocking(
    db: &crate::db::Db,
    path: &str,
    encoding_override: Option<&str>,
) -> Result<FileContent, String> {
    let file = ensure_allowed(path, db)?;
    let meta = std::fs::metadata(&file).map_err(|e| format!("stat {}: {e}", file.display()))?;
    if is_image(&file) {
        if meta.len() > MAX_IMAGE_BYTES as u64 {
            return Err("image exceeds 5MB preview limit".to_string());
        }
        let bytes = std::fs::read(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
        let data_url = format!(
            "data:{};base64,{}",
            image_mime(&file),
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        return Ok(FileContent {
            kind: "image".to_string(),
            text: None,
            data_url: Some(data_url),
            truncated: false,
            encoding: None,
            bom: false,
            decode_error: false,
            line_ending: None,
        });
    }
    let mut bytes = Vec::new();
    {
        use std::io::Read;
        let f = std::fs::File::open(&file).map_err(|e| format!("open {}: {e}", file.display()))?;
        let mut limited = f.take((MAX_READ_BYTES + 1) as u64);
        limited
            .read_to_end(&mut bytes)
            .map_err(|e| format!("read {}: {e}", file.display()))?;
    }
    let truncated = bytes.len() > MAX_READ_BYTES;
    if truncated {
        bytes.truncate(MAX_READ_BYTES);
        // A byte cap can split a UTF-8 scalar. Drop only the incomplete suffix
        // so the valid prefix is not mistaken for legacy-encoded text.
        if let Err(error) = std::str::from_utf8(&bytes) {
            if error.error_len().is_none() {
                bytes.truncate(error.valid_up_to());
            }
        }
    }
    // Binary detection: NUL in the first 8KB.
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Ok(FileContent {
            kind: "binary".to_string(),
            text: None,
            data_url: None,
            truncated: false,
            encoding: None,
            bom: false,
            decode_error: false,
            line_ending: None,
        });
    }
    let (text, encoding, bom, decode_error, line_ending) =
        decode_text(&bytes, encoding_override, !truncated)?;
    Ok(FileContent {
        kind: "text".to_string(),
        text: Some(text),
        data_url: None,
        truncated,
        encoding: Some(encoding.name().to_string()),
        bom,
        decode_error,
        line_ending: Some(line_ending.to_string()),
    })
}

#[cfg(test)]
mod tests;

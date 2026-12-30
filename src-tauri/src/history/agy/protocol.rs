pub(super) struct ProtoText {
    pub(super) depth: u8,
    pub(super) field: u64,
    pub(super) text: String,
}

pub(super) fn is_clean_text(text: &str) -> bool {
    text.chars()
        .all(|c| c == '\n' || c == '\r' || c == '\t' || !c.is_control())
}

pub(super) fn proto_strings(buf: &[u8]) -> Vec<ProtoText> {
    let mut out = Vec::new();
    walk_proto(buf, 0, &mut out);
    out
}

fn walk_proto(buf: &[u8], depth: u8, out: &mut Vec<ProtoText>) {
    if depth > 8 {
        return;
    }
    let mut i = 0;
    while i < buf.len() {
        let Some((tag, i2)) = read_varint(buf, i) else {
            break;
        };
        let field = tag >> 3;
        match (tag & 7) as u32 {
            0 => match read_varint(buf, i2) {
                Some((_, n)) => i = n,
                None => break,
            },
            1 if i2 + 8 <= buf.len() => i = i2 + 8,
            5 if i2 + 4 <= buf.len() => i = i2 + 4,
            2 => {
                let Some((len, i3)) = read_varint(buf, i2) else {
                    break;
                };
                let end = i3.saturating_add(len as usize);
                if end > buf.len() {
                    i += 1;
                    continue;
                }
                let chunk = &buf[i3..end];
                if let Ok(s) = std::str::from_utf8(chunk) {
                    if is_clean_text(s) && !s.trim().is_empty() {
                        out.push(ProtoText {
                            depth,
                            field,
                            text: s.to_string(),
                        });
                    }
                }
                // A one-letter prompt is a three-byte submessage (tag, length,
                // text). Never skip the first nested level for short turns.
                if depth == 0 || chunk.len() > 8 {
                    walk_proto(chunk, depth + 1, out);
                }
                i = end;
            }
            _ => i += 1,
        }
    }
}

fn read_varint(buf: &[u8], mut i: usize) -> Option<(u64, usize)> {
    let mut x = 0u64;
    let mut shift = 0;
    while i < buf.len() {
        let b = buf[i];
        i += 1;
        x |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Some((x, i));
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    None
}

use super::*;
pub(super) fn is_clean_text(text: &str) -> bool {
    text.chars()
        .all(|c| c == '\n' || c == '\r' || c == '\t' || !c.is_control())
}

#[derive(Debug)]
pub(super) struct MalformedProto;

/// The outer message wraps the turn. Only depth 1 field 1 (assistant) or
/// field 2 (user) is visible. Never interpret a string or an opaque tool
/// payload as another protobuf message. Fields 3 and 8 are thinking and a
/// duplicate reply respectively. A tool-only step can have no text at all.
pub(super) fn decode_step(kind: i64, mut payload: &[u8]) -> Result<Step, MalformedProto> {
    let mut texts = Vec::new();
    while !payload.is_empty() {
        let (_, body) = read_field(&mut payload)?;
        let Some(mut body) = body else { continue };
        let text_field = match kind {
            STEP_USER => 2,
            STEP_ASSISTANT => 1,
            _ => continue,
        };
        while !body.is_empty() {
            let (field, bytes) = read_field(&mut body)?;
            if field == text_field {
                let text = std::str::from_utf8(bytes.ok_or(MalformedProto)?)
                    .map_err(|_| MalformedProto)?;
                if !is_clean_text(text) {
                    return Err(MalformedProto);
                }
                if !text.trim().is_empty() {
                    texts.push(text.to_owned());
                }
            }
        }
    }
    Ok(Step { kind, texts })
}

/// Consume exactly one field, returning bytes only for length-delimited
/// values. All reads are bounded by the current message, including skips.
fn read_field<'a>(buf: &mut &'a [u8]) -> Result<(u64, Option<&'a [u8]>), MalformedProto> {
    let tag = read_varint(buf)?;
    let field = tag >> 3;
    if field == 0 || field >= 1 << 29 {
        return Err(MalformedProto);
    }
    let wire = tag & 7;
    let len = match wire {
        0 => {
            read_varint(buf)?;
            return Ok((field, None));
        }
        1 => 8,
        2 => usize::try_from(read_varint(buf)?).map_err(|_| MalformedProto)?,
        5 => 4,
        _ => return Err(MalformedProto),
    };
    let (bytes, rest) = buf.split_at_checked(len).ok_or(MalformedProto)?;
    *buf = rest;
    Ok((field, (wire == 2).then_some(bytes)))
}

fn read_varint(buf: &mut &[u8]) -> Result<u64, MalformedProto> {
    let mut value = 0;
    for shift in (0..=63).step_by(7) {
        let (&byte, rest) = buf.split_first().ok_or(MalformedProto)?;
        *buf = rest;
        // A u64 has only one bit left in the tenth byte.
        if shift == 63 && byte > 1 {
            return Err(MalformedProto);
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(MalformedProto)
}

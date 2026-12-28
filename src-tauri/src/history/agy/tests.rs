use super::*;

fn encode_string_field(field: u64, text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let tag = (field << 3) | 2;
    write_varint(&mut out, tag);
    write_varint(&mut out, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
    out
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut b = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            b |= 0x80;
        }
        out.push(b);
        if value == 0 {
            break;
        }
    }
}

mod protocol;
mod visibility;

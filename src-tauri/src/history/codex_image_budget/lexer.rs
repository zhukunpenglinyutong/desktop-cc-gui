use super::{Read, SMALL_STRING_CAP, STREAM_CHUNK_BYTES, STRING_PREFIX_CAP};

struct ByteCursor<R: Read> {
    reader: R,
    buffer: [u8; STREAM_CHUNK_BYTES],
    start: usize,
    end: usize,
    position: u64,
}

impl<R: Read> ByteCursor<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buffer: [0; STREAM_CHUNK_BYTES],
            start: 0,
            end: 0,
            position: 0,
        }
    }

    fn position(&self) -> u64 {
        self.position
    }

    fn fill(&mut self) -> Result<bool, String> {
        if self.start < self.end {
            return Ok(true);
        }
        self.start = 0;
        self.end = self
            .reader
            .read(&mut self.buffer)
            .map_err(|error| format!("read Codex rollout stream: {error}"))?;
        Ok(self.end > 0)
    }

    fn peek(&mut self) -> Result<Option<u8>, String> {
        Ok(self.fill()?.then(|| self.buffer[self.start]))
    }

    fn bump(&mut self) -> Result<Option<u8>, String> {
        if !self.fill()? {
            return Ok(None);
        }
        let byte = self.buffer[self.start];
        self.start += 1;
        self.position += 1;
        Ok(Some(byte))
    }
}

struct StreamString {
    len: usize,
    prefix: [u8; STRING_PREFIX_CAP],
    prefix_len: usize,
    small: Option<Vec<u8>>,
}

impl StreamString {
    fn new() -> Self {
        Self {
            len: 0,
            prefix: [0; STRING_PREFIX_CAP],
            prefix_len: 0,
            small: Some(Vec::new()),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.len = self.len.saturating_add(bytes.len());
        let prefix_take = bytes.len().min(STRING_PREFIX_CAP - self.prefix_len);
        if prefix_take > 0 {
            self.prefix[self.prefix_len..self.prefix_len + prefix_take]
                .copy_from_slice(&bytes[..prefix_take]);
            self.prefix_len += prefix_take;
        }
        if let Some(small) = self.small.as_mut() {
            if small.len().saturating_add(bytes.len()) <= SMALL_STRING_CAP {
                small.extend_from_slice(bytes);
            } else {
                self.small = None;
            }
        }
    }
}

pub(super) enum LineToken {
    ObjectStart,
    ObjectEnd,
    ArrayStart,
    ArrayEnd,
    Colon,
    Comma,
    String {
        start: u64,
        end: u64,
        chars: usize,
        prefix: [u8; STRING_PREFIX_CAP],
        prefix_len: usize,
        small: Option<String>,
    },
    Number(Option<u64>),
    Other,
}

pub(super) struct LineLexer<R: Read> {
    cursor: ByteCursor<R>,
    base: u64,
}

impl<R: Read> LineLexer<R> {
    pub(super) fn new(reader: R, base: u64) -> Self {
        Self {
            cursor: ByteCursor::new(reader),
            base,
        }
    }

    fn read_hex4(&mut self) -> Result<u16, String> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self
                .cursor
                .bump()?
                .ok_or_else(|| "truncated unicode escape".to_string())?;
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u16,
                b'a'..=b'f' => (byte - b'a' + 10) as u16,
                b'A'..=b'F' => (byte - b'A' + 10) as u16,
                _ => return Err("invalid unicode escape".to_string()),
            };
            value = (value << 4) | digit;
        }
        Ok(value)
    }

    pub(super) fn next_token(&mut self) -> Result<Option<LineToken>, String> {
        loop {
            let Some(byte) = self.cursor.peek()? else {
                return Ok(None);
            };
            if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
                self.cursor.bump()?;
                continue;
            }
            break;
        }
        let Some(byte) = self.cursor.peek()? else {
            return Ok(None);
        };
        match byte {
            b'{' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::ObjectStart))
            }
            b'}' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::ObjectEnd))
            }
            b'[' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::ArrayStart))
            }
            b']' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::ArrayEnd))
            }
            b':' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::Colon))
            }
            b',' => {
                self.cursor.bump()?;
                Ok(Some(LineToken::Comma))
            }
            b'"' => self.next_string(),
            b'-' | b'0'..=b'9' => self.next_number(),
            b't' | b'f' | b'n' => self.next_literal(),
            _ => Err(format!("unexpected JSON byte {byte:#x}")),
        }
    }

    fn next_string(&mut self) -> Result<Option<LineToken>, String> {
        let relative_start = self.cursor.position();
        self.cursor.bump()?;
        let mut collected = StreamString::new();
        loop {
            let Some(byte) = self.cursor.bump()? else {
                return Err("unterminated JSON string".to_string());
            };
            match byte {
                b'"' => break,
                b'\\' => {
                    self.decode_escape(&mut collected)?;
                }
                byte if byte < 0x20 => return Err("control byte in JSON string".to_string()),
                byte => collected.push(&[byte]),
            }
        }
        let relative_end = self.cursor.position();
        Ok(Some(LineToken::String {
            start: self.base.saturating_add(relative_start),
            end: self.base.saturating_add(relative_end),
            chars: collected.len,
            prefix: collected.prefix,
            prefix_len: collected.prefix_len,
            small: collected
                .small
                .and_then(|bytes| String::from_utf8(bytes).ok()),
        }))
    }

    fn decode_escape(&mut self, collected: &mut StreamString) -> Result<(), String> {
        let escape = self
            .cursor
            .bump()?
            .ok_or_else(|| "truncated JSON escape".to_string())?;
        match escape {
            b'"' => collected.push(b"\""),
            b'\\' => collected.push(b"\\"),
            b'/' => collected.push(b"/"),
            b'b' => collected.push(&[0x08]),
            b'f' => collected.push(&[0x0c]),
            b'n' => collected.push(b"\n"),
            b'r' => collected.push(b"\r"),
            b't' => collected.push(b"\t"),
            b'u' => {
                let ch = self.unicode_escape()?;
                let mut encoded = [0u8; 4];
                collected.push(ch.encode_utf8(&mut encoded).as_bytes());
            }
            _ => return Err("invalid JSON escape".to_string()),
        }

        Ok(())
    }

    fn unicode_escape(&mut self) -> Result<char, String> {
        let first = self.read_hex4()?;
        let scalar = if (0xd800..=0xdbff).contains(&first) {
            let slash = self
                .cursor
                .bump()?
                .ok_or_else(|| "truncated surrogate pair".to_string())?;
            let kind = self
                .cursor
                .bump()?
                .ok_or_else(|| "truncated surrogate pair".to_string())?;
            if slash != b'\\' || kind != b'u' {
                return Err("invalid surrogate pair".to_string());
            }
            let second = self.read_hex4()?;
            if !(0xdc00..=0xdfff).contains(&second) {
                return Err("invalid low surrogate".to_string());
            }
            0x10000 + (((first - 0xd800) as u32) << 10) + (second - 0xdc00) as u32
        } else if (0xdc00..=0xdfff).contains(&first) {
            return Err("unexpected low surrogate".to_string());
        } else {
            first as u32
        };

        char::from_u32(scalar).ok_or_else(|| "invalid unicode scalar".to_string())
    }
    fn next_number(&mut self) -> Result<Option<LineToken>, String> {
        let mut digits = [0u8; 32];
        let mut len = 0usize;
        let mut negative = false;
        let mut integral = true;
        while let Some(byte) = self.cursor.peek()? {
            let part = byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E');
            if !part {
                break;
            }
            self.cursor.bump()?;
            if byte == b'-' && len == 0 {
                negative = true;
                continue;
            }
            if !byte.is_ascii_digit() {
                integral = false;
            }
            if len < digits.len() {
                digits[len] = byte;
                len += 1;
            } else {
                integral = false;
            }
        }
        let value = (integral && !negative)
            .then(|| {
                std::str::from_utf8(&digits[..len])
                    .ok()?
                    .parse::<u64>()
                    .ok()
            })
            .flatten();
        Ok(Some(LineToken::Number(value)))
    }

    fn next_literal(&mut self) -> Result<Option<LineToken>, String> {
        let byte = self
            .cursor
            .bump()?
            .ok_or_else(|| "truncated JSON literal".to_string())?;
        let rest: &[u8] = match byte {
            b't' => b"rue",
            b'f' => b"alse",
            b'n' => b"ull",
            _ => return Err("invalid JSON literal".to_string()),
        };
        for expected in rest {
            if self.cursor.bump()? != Some(*expected) {
                return Err("invalid JSON literal".to_string());
            }
        }
        Ok(Some(LineToken::Other))
    }
}

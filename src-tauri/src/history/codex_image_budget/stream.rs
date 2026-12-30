use super::{
    lexer::{LineLexer, LineToken},
    BufRead, ClassifiedLine, File, ImageSpan, Path, Read, Seek, SeekFrom, StreamedLineInfo,
    CONTEXTUAL_PREFIXES, LARGE_LINE_THRESHOLD,
};

pub(super) fn read_line_classified<R: BufRead>(
    reader: &mut R,
    remaining: u64,
) -> std::io::Result<Option<ClassifiedLine>> {
    let mut small = Vec::new();
    let mut consumed = 0u64;
    let mut large = false;
    while consumed < remaining {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let available = buf.len().min((remaining - consumed) as usize);
        let slice = &buf[..available];
        if let Some(newline) = slice.iter().position(|&byte| byte == b'\n') {
            let take = newline + 1;
            if !large {
                if small.len().saturating_add(take) <= LARGE_LINE_THRESHOLD {
                    small.extend_from_slice(&slice[..take]);
                    reader.consume(take);
                    return Ok(Some(ClassifiedLine::Small(small)));
                }
            }
            let body_len = consumed.saturating_add(newline as u64);
            reader.consume(take);
            return Ok(Some(ClassifiedLine::Large {
                body_len,
                total_len: consumed.saturating_add(take as u64),
            }));
        }
        let take = slice.len();
        if !large {
            if small.len().saturating_add(take) <= LARGE_LINE_THRESHOLD {
                small.extend_from_slice(slice);
            } else {
                large = true;
                small = Vec::new();
            }
        }
        reader.consume(take);
        consumed = consumed.saturating_add(take as u64);
    }
    if consumed == 0 {
        return Ok(None);
    }
    Ok(Some(if large {
        ClassifiedLine::Large {
            body_len: consumed,
            total_len: consumed,
        }
    } else {
        ClassifiedLine::Small(small)
    }))
}

impl ClassifiedLine {
    pub(super) fn len(&self) -> u64 {
        match self {
            Self::Small(line) => line.len() as u64,
            Self::Large { total_len, .. } => *total_len,
        }
    }
}
struct ObjectFrame {
    is_root: bool,
    is_payload: bool,
    is_content_item: bool,
    type_value: Option<String>,
    image_url: Option<ImageSpan>,
    expecting_key: bool,
    pending_key: Option<String>,
}

impl ObjectFrame {
    fn new(is_root: bool, is_payload: bool, is_content_item: bool) -> Self {
        Self {
            is_root,
            is_payload,
            is_content_item,
            type_value: None,
            image_url: None,
            expecting_key: true,
            pending_key: None,
        }
    }
}

enum Frame {
    Object(ObjectFrame),
    Array { is_payload_content: bool },
}

#[derive(Default)]
struct StreamLineParser {
    frames: Vec<Frame>,
    root_type: Option<String>,
    payload_type: Option<String>,
    payload_role: Option<String>,
    payload_num_turns: Option<usize>,
    contextual_content: bool,
    info: StreamedLineInfo,
}

impl StreamLineParser {
    fn fail(message: &str) -> String {
        message.to_string()
    }

    fn take_pending_key(&mut self) -> (bool, bool, bool, Option<String>) {
        match self.frames.last_mut() {
            Some(Frame::Object(frame)) if !frame.expecting_key => {
                let key = frame.pending_key.take();
                frame.expecting_key = true;
                (frame.is_root, frame.is_payload, frame.is_content_item, key)
            }
            _ => (false, false, false, None),
        }
    }

    fn start_object(&mut self) {
        let mut is_payload = false;
        if let Some(Frame::Object(parent)) = self.frames.last_mut() {
            let key = parent.pending_key.take();
            parent.expecting_key = true;
            is_payload = parent.is_root && key.as_deref() == Some("payload");
        }
        let is_root = self.frames.is_empty();
        let is_content_item = matches!(
            self.frames.last(),
            Some(Frame::Array {
                is_payload_content: true
            })
        );
        self.frames.push(Frame::Object(ObjectFrame::new(
            is_root,
            is_payload,
            is_content_item,
        )));
    }

    fn end_object(&mut self) -> Result<(), String> {
        let Some(Frame::Object(frame)) = self.frames.pop() else {
            return Err(Self::fail("mismatched JSON object end"));
        };
        if frame.type_value.as_deref() == Some("input_image") {
            if let Some(span) = frame.image_url {
                self.info.images.push(span);
            }
        }
        if self.frames.is_empty() {
            self.finish_root();
        }

        Ok(())
    }

    fn string(&mut self, span: ImageSpan, prefix: &[u8], small: Option<String>) {
        let is_key = matches!(
            self.frames.last(),
            Some(Frame::Object(frame)) if frame.expecting_key
        );
        if is_key {
            if let Some(Frame::Object(frame)) = self.frames.last_mut() {
                frame.pending_key = small;
                frame.expecting_key = false;
            }
            return;
        }
        let (_, is_payload, is_content_item, key) = self.take_pending_key();
        let key = key.unwrap_or_default();
        if let Some(Frame::Object(frame)) = self.frames.last_mut() {
            if key == "type" {
                frame.type_value = small.clone();
            }
            if key == "image_url" && prefix.starts_with(b"data:") {
                frame.image_url = Some(span);
            }
        }
        if key == "type" {
            if matches!(self.frames.last(), Some(Frame::Object(frame)) if frame.is_root) {
                self.root_type = small.clone();
            }
            if is_payload {
                self.payload_type = small;
            }
        } else if key == "id" && is_payload {
            self.info.owner = small;
        } else if key == "role" && is_payload {
            self.payload_role = small;
        } else if is_content_item && matches!(key.as_str(), "text" | "input_text") {
            if prefix_is_contextual(prefix) {
                self.contextual_content = true;
            }
        }
    }

    fn feed(&mut self, token: LineToken) -> Result<(), String> {
        match token {
            LineToken::ObjectStart => self.start_object(),
            LineToken::ObjectEnd => self.end_object()?,
            LineToken::ArrayStart => {
                let mut is_payload_content = false;
                if let Some(Frame::Object(parent)) = self.frames.last_mut() {
                    let key = parent.pending_key.take();
                    parent.expecting_key = true;
                    is_payload_content = parent.is_payload && key.as_deref() == Some("content");
                }
                self.frames.push(Frame::Array { is_payload_content });
            }
            LineToken::ArrayEnd => {
                if !matches!(self.frames.pop(), Some(Frame::Array { .. })) {
                    return Err(Self::fail("mismatched JSON array end"));
                }
            }
            LineToken::Colon | LineToken::Comma => {}
            LineToken::String {
                start,
                end,
                chars,
                prefix,
                prefix_len,
                small,
            } => self.string(
                ImageSpan { start, end, chars },
                &prefix[..prefix_len],
                small,
            ),
            LineToken::Number(value) => {
                let (_, is_payload, _, key) = self.take_pending_key();
                if is_payload && key.as_deref() == Some("num_turns") {
                    self.payload_num_turns = value.and_then(|value| usize::try_from(value).ok());
                }
            }
            LineToken::Other => {
                self.take_pending_key();
            }
        }
        Ok(())
    }

    fn finish_root(&mut self) {
        self.info.compaction = self.root_type.as_deref() == Some("compacted")
            || self.payload_type.as_deref() == Some("compacted");
        if self.root_type.as_deref() == Some("event_msg")
            && self.payload_type.as_deref() == Some("thread_rolled_back")
        {
            self.info.rollback_turns = self.payload_num_turns;
        }
        self.info.user_turn = self.root_type.as_deref() == Some("response_item")
            && self.payload_type.as_deref() == Some("message")
            && self.payload_role.as_deref() == Some("user")
            && !self.contextual_content;
    }

    fn finish(mut self) -> Result<StreamedLineInfo, String> {
        if !self.frames.is_empty() {
            return Err(Self::fail("unbalanced JSON line"));
        }
        if self.info.images.is_empty()
            && self.root_type.is_none()
            && self.payload_type.is_none()
            && self.info.owner.is_none()
        {
            return Err(Self::fail("empty JSON line"));
        }
        if self.root_type.is_some() {
            self.finish_root();
        }
        Ok(self.info)
    }
}

fn prefix_is_contextual(prefix: &[u8]) -> bool {
    let start = prefix
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(prefix.len());
    let prefix = &prefix[start..];
    CONTEXTUAL_PREFIXES.iter().any(|candidate| {
        prefix.len() >= candidate.len()
            && prefix[..candidate.len()].eq_ignore_ascii_case(candidate.as_bytes())
    })
}

pub(super) fn scan_streamed_line(
    path: &Path,
    start: u64,
    body_len: u64,
) -> Result<StreamedLineInfo, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("open Codex rollout {}: {error}", path.display()))?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("seek Codex rollout {}: {error}", path.display()))?;
    let mut lexer = LineLexer::new(file.take(body_len), start);
    let mut parser = StreamLineParser::default();
    while let Some(token) = lexer.next_token()? {
        parser.feed(token)?;
    }
    parser.finish()
}

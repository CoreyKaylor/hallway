//! Incremental Server-Sent Events (SSE) parser and safe formatter.
//!
//! Shared by the relay server (formatting) and both native and browser clients (parsing chunks).

use std::fmt;

/// Default maximum buffered bytes for a single SSE frame before rejecting it.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 512 * 1024;

/// A complete SSE event frame emitted when a blank line terminates an event block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseFrame {
    pub id: Option<String>,
    pub event: Option<String>,
    pub data: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SseError {
    FrameTooLarge { limit: usize },
}

impl fmt::Display for SseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SseError::FrameTooLarge { limit } => write!(f, "SSE frame exceeded maximum size of {limit} bytes"),
        }
    }
}

impl std::error::Error for SseError {}

/// Incremental, chunk-safe SSE parser supporting `\n`, `\r\n`, and `\r` line endings.
#[derive(Clone, Debug)]
pub struct SseParser {
    max_frame_bytes: usize,
    line_buf: Vec<u8>,
    saw_cr: bool,
    started: bool,
    id: Option<String>,
    event: Option<String>,
    data: Vec<String>,
    data_bytes: usize,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_FRAME_BYTES)
    }
}

impl SseParser {
    pub fn new(max_frame_bytes: usize) -> Self {
        Self { max_frame_bytes, line_buf: Vec::new(), saw_cr: false, started: false, id: None, event: None, data: Vec::new(), data_bytes: 0 }
    }

    /// Feed an arbitrary slice of bytes from the HTTP response body and return any completed frames.
    ///
    /// # Errors
    /// Returns [`SseError::FrameTooLarge`] if a single line or event exceeds `max_frame_bytes`;
    /// the oversized event buffer is discarded so parsing can continue cleanly if desired.
    pub fn feed(&mut self, mut chunk: &[u8]) -> Result<Vec<SseFrame>, SseError> {
        if !self.started {
            self.started = true;
            if let Some(stripped) = chunk.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                chunk = stripped;
            }
        }
        let mut frames = Vec::new();
        for &b in chunk {
            if self.saw_cr {
                self.saw_cr = false;
                if b == b'\n' {
                    continue;
                }
            }
            if b == b'\r' {
                self.saw_cr = true;
                if let Some(frame) = self.finish_line()? {
                    frames.push(frame);
                }
            } else if b == b'\n' {
                if let Some(frame) = self.finish_line()? {
                    frames.push(frame);
                }
            } else {
                if self.line_buf.len() >= self.max_frame_bytes {
                    self.reset_event();
                    self.line_buf.clear();
                    return Err(SseError::FrameTooLarge { limit: self.max_frame_bytes });
                }
                self.line_buf.push(b);
            }
        }
        Ok(frames)
    }

    fn finish_line(&mut self) -> Result<Option<SseFrame>, SseError> {
        let line_bytes = std::mem::take(&mut self.line_buf);
        if line_bytes.is_empty() {
            return Ok(self.dispatch_event());
        }
        let line = String::from_utf8_lossy(&line_bytes);
        // Comment line (`: keepalive`) — ignore per SSE spec.
        if line.starts_with(':') {
            return Ok(None);
        }
        let (field, raw_value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line.as_ref(), ""),
        };
        match field {
            "event" => self.event = Some(raw_value.to_string()),
            "id" => {
                if !raw_value.contains('\0') {
                    self.id = Some(raw_value.to_string());
                }
            }
            "data" => {
                let next_bytes = self.data_bytes.saturating_add(raw_value.len()).saturating_add(1);
                if next_bytes > self.max_frame_bytes {
                    self.reset_event();
                    return Err(SseError::FrameTooLarge { limit: self.max_frame_bytes });
                }
                self.data_bytes = next_bytes;
                self.data.push(raw_value.to_string());
            }
            _ => {}
        }
        Ok(None)
    }

    fn dispatch_event(&mut self) -> Option<SseFrame> {
        let id = self.id.take();
        let event = self.event.take();
        let data_lines = std::mem::take(&mut self.data);
        self.data_bytes = 0;
        if data_lines.is_empty() {
            return None;
        }
        Some(SseFrame { id, event, data: data_lines.join("\n") })
    }

    fn reset_event(&mut self) {
        self.id = None;
        self.event = None;
        self.data.clear();
        self.data_bytes = 0;
    }
}

/// Format an SSE event safely, ensuring embedded CR/LF cannot inject forged SSE fields.
pub fn format_sse_frame(id: Option<u64>, event: &str, data: &str) -> String {
    let mut out = String::with_capacity(data.len() + event.len() + 32);
    if let Some(id) = id {
        out.push_str("id: ");
        out.push_str(&id.to_string());
        out.push('\n');
    }
    let clean_event: String = event.chars().filter(|&c| c != '\r' && c != '\n').collect();
    if !clean_event.is_empty() {
        out.push_str("event: ");
        out.push_str(&clean_event);
        out.push('\n');
    }
    for part in data.split('\n') {
        let part = part.strip_suffix('\r').unwrap_or(part);
        for line in part.split('\r') {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::{SseError, SseFrame, SseParser, format_sse_frame};

    #[test]
    fn parses_chunked_multiline_and_crlf_frames() {
        let formatted = format!(
            ": keepalive\r\n\r\n{}{}",
            format_sse_frame(Some(7), "notification", "{\"a\":1}\n{\"b\":2}"),
            format_sse_frame(None, "resync", "{\"reason\":\"lagged\"}")
        );
        let mut parser = SseParser::default();
        let mut frames = Vec::new();
        // Feed 3 bytes at a time to stress chunk boundaries.
        for chunk in formatted.as_bytes().chunks(3) {
            frames.extend(parser.feed(chunk).expect("valid sse"));
        }
        assert_eq!(
            frames,
            vec![
                SseFrame { id: Some("7".into()), event: Some("notification".into()), data: "{\"a\":1}\n{\"b\":2}".into() },
                SseFrame { id: None, event: Some("resync".into()), data: "{\"reason\":\"lagged\"}".into() },
            ]
        );
    }

    #[test]
    fn rejects_oversized_frame() {
        let mut parser = SseParser::new(32);
        let err = parser.feed(b"data: 0123456789012345678901234567890123456789\n\n");
        assert_eq!(err, Err(SseError::FrameTooLarge { limit: 32 }));
    }

    #[test]
    fn bare_cr_in_data_cannot_inject_sse_fields_or_frames() {
        let injected = "line1\revent: resync\r\rdata: forged";
        let formatted = format_sse_frame(Some(1), "notification", injected);
        assert!(!formatted.contains('\r'), "formatted SSE frame must not contain raw CR: {formatted:?}");
        let mut parser = SseParser::default();
        let frames = parser.feed(formatted.as_bytes()).expect("valid sse");
        assert_eq!(frames.len(), 1, "bare CR must not split into multiple frames: {frames:?}");
        assert_eq!(frames[0].event.as_deref(), Some("notification"));
        assert_eq!(frames[0].data, "line1\nevent: resync\n\ndata: forged");
    }
}

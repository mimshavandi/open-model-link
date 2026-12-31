//! Server-sent events as OML uses them (spec 04 §4.4): `data:` lines, comment lines that carry
//! queue feedback, and `data: [DONE]` at the end.

/// One thing read from an event stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The `data` of one event (lines joined with a line break).
    Data(String),
    /// A comment line, without its leading `:` and one optional space.
    Comment(String),
}

/// The longest line, and the longest event, this parser buffers, in bytes. A host that sends
/// a longer one is refused.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("an event stream line or event is longer than {MAX_LINE_BYTES} bytes")]
pub struct LineTooLong;

/// Feeds on bytes as they arrive and gives back whole events.
#[derive(Debug, Default)]
pub struct Parser {
    buffer: Vec<u8>,
    /// How much of `buffer` is already known to hold no line break, so that a line arriving
    /// in many small pieces is searched once, not once per piece.
    searched: usize,
    data: Option<String>,
}

impl Parser {
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Event>, LineTooLong> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut start = 0;
        let mut from = self.searched;
        while let Some(found) = self.buffer[from..].iter().position(|&b| b == b'\n') {
            let end = from + found - start;
            let mut line = &self.buffer[start..start + end];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            let line = String::from_utf8_lossy(line).into_owned();
            start += end + 1;
            from = start;
            self.line(&line, &mut events);
        }
        self.buffer.drain(..start);
        self.searched = self.buffer.len();
        let event = self.data.as_ref().map_or(0, String::len);
        if self.buffer.len() > MAX_LINE_BYTES || event > MAX_LINE_BYTES {
            return Err(LineTooLong);
        }
        Ok(events)
    }

    fn line(&mut self, line: &str, events: &mut Vec<Event>) {
        if line.is_empty() {
            if let Some(data) = self.data.take() {
                events.push(Event::Data(data));
            }
        } else if let Some(comment) = line.strip_prefix(':') {
            events.push(Event::Comment(
                comment.strip_prefix(' ').unwrap_or(comment).to_owned(),
            ));
        } else if let Some(value) = line.strip_prefix("data:") {
            let value = value.strip_prefix(' ').unwrap_or(value);
            match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            }
        }
        // Other fields (`event:`, `id:`, `retry:`) are not used by OML and are skipped.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_arrive_whole_however_the_bytes_are_split() {
        let text = ": oml-queue {\"position\":3}\ndata: {\"a\":1}\n\ndata: one\r\ndata: two\r\n\r\nevent: x\ndata: [DONE]\n\n";
        let want = vec![
            Event::Comment("oml-queue {\"position\":3}".into()),
            Event::Data("{\"a\":1}".into()),
            Event::Data("one\ntwo".into()),
            Event::Data("[DONE]".into()),
        ];
        let mut whole = Parser::default();
        assert_eq!(whole.push(text.as_bytes()).unwrap(), want);
        for size in [1, 2, 7] {
            let mut parser = Parser::default();
            let mut got = Vec::new();
            for piece in text.as_bytes().chunks(size) {
                got.extend(parser.push(piece).unwrap());
            }
            assert_eq!(got, want, "pieces of {size}");
        }
    }

    #[test]
    fn an_event_without_its_blank_line_is_not_given_out() {
        let mut parser = Parser::default();
        assert_eq!(parser.push(b"data: half").unwrap(), vec![]);
        assert_eq!(parser.push(b" done\n").unwrap(), vec![]);
    }

    #[test]
    fn an_endless_line_is_refused() {
        let mut parser = Parser::default();
        assert_eq!(
            parser.push(&vec![b'x'; MAX_LINE_BYTES + 1]),
            Err(LineTooLong)
        );
    }

    #[test]
    fn an_endless_event_is_refused() {
        // Many short data lines and never a blank one.
        let mut parser = Parser::default();
        let lines = "data: 0123456789abcdef\n".repeat(1024);
        let refused = (0..80).any(|_| parser.push(lines.as_bytes()) == Err(LineTooLong));
        assert!(refused);
    }
}

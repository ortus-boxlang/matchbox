//! Splitting a streamed response into lines and Server-Sent Events, ported from BoxLang's `BufferedReader`
//! use and `SSEParser`.

/// Splits decoded text into lines as Java's `BufferedReader.readLine` does: a line ends at `\n`, `\r` or `\r\n`,
/// and the ending is not part of the line.
#[derive(Default)]
pub(super) struct LineSplitter {
    /// Text received after the last line ending.
    pending: String,
    /// Whether the last character seen was `\r`, so a `\n` that follows belongs to the same ending.
    after_cr: bool,
}

impl LineSplitter {
    /// Adds text and returns the lines it completed.
    pub(super) fn push(&mut self, text: &str) -> Vec<String> {
        let mut lines = Vec::new();
        for c in text.chars() {
            if self.after_cr {
                self.after_cr = false;
                if c == '\n' {
                    continue;
                }
            }
            match c {
                '\n' => lines.push(std::mem::take(&mut self.pending)),
                '\r' => {
                    lines.push(std::mem::take(&mut self.pending));
                    self.after_cr = true;
                }
                _ => self.pending.push(c),
            }
        }
        lines
    }

    /// The last line, when the text ended without a line ending.
    pub(super) fn finish(&mut self) -> Option<String> {
        (!self.pending.is_empty()).then(|| std::mem::take(&mut self.pending))
    }
}

/// One Server-Sent Event: its data, and its event type and id when the stream gave them.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Event {
    /// The data lines, joined by `\n`.
    pub(super) data: String,
    /// The `event:` field, or `None`.
    pub(super) event: Option<String>,
    /// The `id:` field, or `None`.
    pub(super) id: Option<String>,
}

/// Reads Server-Sent Events line by line, as BoxLang's `SSEParser`.
#[derive(Default)]
pub(super) struct EventParser {
    /// The data of the event being read.
    data: String,
    /// The `event:` field of the event being read.
    event: Option<String>,
    /// The `id:` field of the event being read.
    id: Option<String>,
}

impl EventParser {
    /// Reads one line. An empty line ends the event and returns it, even when it has no data. Comments, lines
    /// without a colon and unknown fields are ignored; `retry:` is read and ignored, as BoxLang does.
    pub(super) fn line(&mut self, line: &str) -> Option<Event> {
        if line.is_empty() {
            return Some(Event {
                data: std::mem::take(&mut self.data),
                event: self.event.take(),
                id: self.id.take(),
            });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':')?;
        let value = value.trim();
        match field {
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            "event" => self.event = Some(value.to_string()),
            "id" => self.id = Some(value.to_string()),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines end at any of the three endings, across pushes.
    #[test]
    fn lines_split_like_readline() {
        let mut splitter = LineSplitter::default();
        assert_eq!(splitter.push("a\r"), vec!["a"]);
        assert_eq!(splitter.push("\nb\nc\rd"), vec!["b", "c"]);
        assert_eq!(splitter.finish(), Some("d".to_string()));
        assert_eq!(splitter.finish(), None);
    }

    /// Events collect data lines and end at a blank line.
    #[test]
    fn events_parse() {
        let mut parser = EventParser::default();
        assert_eq!(parser.line(": comment"), None);
        assert_eq!(parser.line("event: tick"), None);
        assert_eq!(parser.line("data: one"), None);
        assert_eq!(parser.line("data:two"), None);
        assert_eq!(parser.line("id: 7"), None);
        assert_eq!(
            parser.line(""),
            Some(Event { data: "one\ntwo".into(), event: Some("tick".into()), id: Some("7".into()) })
        );
        assert_eq!(parser.line(""), Some(Event { data: String::new(), event: None, id: None }));
    }
}

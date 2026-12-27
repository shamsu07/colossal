//! What a model says, taken out of the stream in which its provider writes it, so that no client needs
//! a parser.

use serde_json::Value;

use crate::answer::Speech;

/// The longest event that is read. One that is longer says nothing that people read.
const LONGEST: usize = 256 << 10;

/// Reads the body of one answer, in parts of any size.
pub(super) struct Reader {
    speech: Speech,
    /// The place in the body of the next byte.
    at: u64,
    /// The start of an event, or of a character.
    held: Vec<u8>,
    /// Until the next event begins, what comes is the end of one that is lost.
    is_lost: bool,
}

/// What came of a part.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Said {
    pub(super) text: String,
    /// Whether something before it is missing.
    pub(super) missed: bool,
}

impl Reader {
    pub(super) fn new(speech: Speech) -> Self {
        Self {
            speech,
            at: 0,
            held: Vec::new(),
            is_lost: false,
        }
    }

    pub(super) fn hear(&mut self, at: u64, bytes: &[u8]) -> Said {
        let missed = at != self.at;
        self.at = at.saturating_add(bytes.len() as u64);
        if missed {
            self.held.clear();
            self.is_lost = true;
        }
        self.held.extend(bytes);
        let text = match self.speech {
            Speech::Other => self.characters(),
            Speech::Messages | Speech::ChatCompletions | Speech::Responses => self.events(),
        };
        Said { text, missed }
    }

    /// All but the start of a character whose end is still to come.
    fn characters(&mut self) -> String {
        self.is_lost = false;
        let whole = match std::str::from_utf8(&self.held) {
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Ok(_) | Err(_) => self.held.len(),
        };
        let bytes: Vec<u8> = self.held.drain(..whole).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn events(&mut self) -> String {
        let mut text = String::new();
        let mut from = 0;
        while let Some(line) = self.held[from..].iter().position(|byte| *byte == b'\n') {
            let line = &self.held[from..from + line];
            from += line.len() + 1;
            // The rest of a line that began before the gap.
            if std::mem::take(&mut self.is_lost) {
                continue;
            }
            // Each of these providers writes an event's data in one line.
            if let Some(data) = line.strip_prefix(b"data:")
                && let Ok(event) = serde_json::from_slice(data)
                && let Some(said) = said(self.speech, &event)
            {
                text.push_str(said);
            }
        }
        self.held.drain(..from);
        if self.held.len() > LONGEST {
            self.held.clear();
            self.is_lost = true;
        }
        text
    }
}

fn said(speech: Speech, event: &Value) -> Option<&str> {
    match speech {
        Speech::Messages => (event["type"] == "content_block_delta")
            .then(|| event["delta"]["text"].as_str())
            .flatten(),
        Speech::ChatCompletions => {
            let mut choices = event["choices"].as_array()?.iter();
            let first = choices.find(|choice| choice["index"] == 0)?;
            first["delta"]["content"].as_str()
        }
        Speech::Responses => (event["type"] == "response.output_text.delta")
            .then(|| event["delta"].as_str())
            .flatten(),
        Speech::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGES: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,",
        "\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hm\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,",
        "\"delta\":{\"type\":\"text_delta\",\"text\":\"Größe \"}}\n\n",
        "event: ping\ndata: {\"type\":\"ping\"}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,",
        "\"delta\":{\"type\":\"text_delta\",\"text\":\"zählt\"}}\n\n",
    );
    const CHAT: &str = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"index\":1,\"delta\":{\"content\":\"other\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Größe \"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"zählt\"}}]}\r\n\r\n",
        "data: {\"choices\":[],\"usage\":{}}\r\n\r\ndata: [DONE]\r\n\r\n",
    );
    const RESPONSES: &str = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Größe \"}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"zählt\"}\n\n",
        "event: response.output_text.done\n",
        "data: {\"type\":\"response.output_text.done\",\"text\":\"Größe zählt\"}\n\n",
    );

    /// Everything that is said if the body comes in parts of this size, without those in `lost`.
    fn hear(speech: Speech, body: &[u8], size: usize, lost: &[usize]) -> (String, usize) {
        let mut reader = Reader::new(speech);
        let (mut text, mut gaps) = (String::new(), 0);
        for (index, part) in body.chunks(size).enumerate() {
            if lost.contains(&index) {
                continue;
            }
            let said = reader.hear((index * size) as u64, part);
            text.push_str(&said.text);
            gaps += usize::from(said.missed);
        }
        (text, gaps)
    }

    #[test]
    fn the_text_is_the_same_however_the_stream_is_cut() {
        for (speech, body) in [
            (Speech::Messages, MESSAGES),
            (Speech::ChatCompletions, CHAT),
            (Speech::Responses, RESPONSES),
        ] {
            for size in 1..body.len() {
                let heard = hear(speech, body.as_bytes(), size, &[]);
                assert_eq!(heard, ("Größe zählt".to_owned(), 0), "{speech:?} by {size}");
            }
        }
    }

    #[test]
    fn what_nobody_knows_how_to_read_comes_as_it_is() {
        for size in 1..CHAT.len() {
            let heard = hear(Speech::Other, CHAT.as_bytes(), size, &[]);
            assert_eq!(heard, (CHAT.to_owned(), 0));
        }
        let (text, _) = hear(Speech::Other, b"a\xffb", 1, &[]);
        assert_eq!(text, "a\u{fffd}b");
    }

    #[test]
    fn after_a_gap_the_next_whole_event_is_read() {
        let body = MESSAGES.as_bytes();
        for lost in 0..body.len() / 20 {
            let (text, gaps) = hear(Speech::Messages, body, 20, &[lost]);
            assert_eq!(gaps, 1);
            let parts = ["", "Größe ", "zählt", "Größe zählt"];
            assert!(parts.contains(&&*text), "{text:?} without part {lost}");
        }
    }

    #[test]
    fn a_line_without_an_end_takes_no_more_than_its_share() {
        let mut reader = Reader::new(Speech::Messages);
        let part = [b'x'; 1 << 10];
        for index in 0..1_000 {
            reader.hear(index << 10, &part);
            assert!(reader.held.len() <= LONGEST + part.len());
        }
        let said = reader.hear(1_000 << 10, format!("\n{MESSAGES}").as_bytes());
        assert_eq!(said.text, "Größe zählt");
    }
}

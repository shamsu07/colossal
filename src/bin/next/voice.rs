//! What models say, on a terminal as it comes. It is a courtesy: the reply at the end is what counts.
//!
//! Several may speak at once. The first one is heard, until one of a later step speaks.

use crate::client::{Speech, Words};
use crate::screen::Screen;

pub(crate) struct Voice {
    screen: Screen,
    speaker: Option<Speaker>,
}

struct Speaker {
    /// The turn, the step, and the place in the step.
    call: [u64; 3],
    attempt: u32,
    said: String,
}

impl Voice {
    pub(crate) fn new(screen: Screen) -> Self {
        let speaker = None;
        Self { screen, speaker }
    }

    pub(crate) fn hear(&mut self, speech: &Speech) {
        match speech {
            Speech::Words(words) => self.words(words),
            Speech::Missed => self.miss(),
        }
    }

    /// Whether something of it is on the screen.
    pub(crate) fn has_begun(&self) -> bool {
        self.speaker.is_some()
    }

    fn words(&mut self, words: &Words) {
        let Some(call) = number(&words.call) else {
            return;
        };
        let new = || Speaker {
            call,
            attempt: words.attempt,
            said: String::new(),
        };
        let mut speaker = self.speaker.take().unwrap_or_else(new);
        let is_later = call[..2] > speaker.call[..2];
        let is_anew = call == speaker.call && words.attempt > speaker.attempt;
        if is_later || is_anew {
            self.screen.say("\n\n");
            speaker = new();
        }
        if call == speaker.call && words.attempt == speaker.attempt {
            self.screen.say(&words.text);
            speaker.said += &words.text;
        }
        self.speaker = Some(speaker);
    }

    /// Some words are missing.
    fn miss(&mut self) {
        if let Some(speaker) = &mut self.speaker {
            self.screen.say(" … ");
            speaker.said += " … ";
        }
    }

    /// Nobody will say more. Returns what the last one said, if it is on the screen, where the line has
    /// no end yet.
    pub(crate) fn end(self) -> Option<String> {
        let said = self.speaker?.said;
        self.screen.say("").then_some(said)
    }
}

fn number(call: &str) -> Option<[u64; 3]> {
    let parts: Vec<u64> = call
        .split('.')
        .map_while(|part| part.parse().ok())
        .collect();
    parts.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Form;

    fn hear(all: &[(&str, u32, &str)]) -> String {
        let mut voice = Voice::new(Screen::new(Form::Text));
        for (call, attempt, text) in all {
            let (call, text) = ((*call).to_owned(), (*text).to_owned());
            let attempt = *attempt;
            voice.words(&Words {
                call,
                attempt,
                text,
            });
        }
        voice.speaker.unwrap().said
    }

    #[test]
    fn one_speaks_at_a_time() {
        assert_eq!(
            hear(&[("2.1.0", 1, "a "), ("2.1.1", 1, "x"), ("2.1.0", 1, "b")]),
            "a b"
        );
        assert_eq!(
            hear(&[("2.1.0", 1, "a"), ("2.2.1", 1, "b"), ("2.1.0", 1, "c")]),
            "b"
        );
        assert_eq!(hear(&[("2.9.0", 1, "a"), ("2.10.0", 1, "b")]), "b");
    }

    #[test]
    fn a_call_that_is_sent_again_starts_over() {
        assert_eq!(
            hear(&[("2.1.0", 1, "A qui"), ("2.1.0", 2, "A quiet ")]),
            "A quiet "
        );
        assert_eq!(hear(&[("2.1.0", 2, "A "), ("2.1.0", 1, "B")]), "A ");
    }
}

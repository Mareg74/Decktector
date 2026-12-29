//! What the desk answers to a login.
//!
//! The texts looked for are an assumption still to be validated on a real
//! grandMA2 (see [`super`]). Nothing read here may reach a log, an error or
//! the status: a desk may echo the login line, password included.

/// How much of the reply is kept while the login is undecided. Far more than
/// a greeting and an answer; older text is dropped.
const MAX_REPLY_LENGTH: usize = 4096;

const ACCEPTED: &[&str] = &["logged in as"];
const REFUSED: &[&str] = &["no login", "login failed", "wrong password"];

/// Telnet's "interpret as command" byte and the commands that matter here.
const IAC: char = '\u{ff}';
const SUBNEGOTIATION_START: char = '\u{fa}';
const SUBNEGOTIATION_END: char = '\u{f0}';
/// WILL, WONT, DO and DONT, each followed by an option.
const WILL: char = '\u{fb}';
const DONT: char = '\u{fe}';

const ESCAPE: char = '\u{1b}';
const BELL: char = '\u{7}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LoginOutcome {
    Accepted,
    Refused,
}

/// The reply so far, however it was cut into reads.
#[derive(Default)]
pub(super) struct ReplyBuffer(Vec<u8>);

impl ReplyBuffer {
    /// Takes in what was just read and tells what the whole reply means.
    pub fn push(&mut self, bytes: &[u8]) -> Option<LoginOutcome> {
        self.0.extend_from_slice(bytes);
        // One char per byte, so that telnet commands, which are not valid
        // UTF-8, survive; the texts looked for are plain ASCII.
        let text: String = self.0.iter().copied().map(char::from).collect();
        let excess = self.0.len().saturating_sub(MAX_REPLY_LENGTH);
        self.0.drain(..excess);
        classify_reply(&text)
    }
}

/// Finds the login's outcome in `text`, one char per byte received. Ignores
/// case, telnet commands and ANSI escapes. Should `text` hold both outcomes,
/// the last one counts.
pub(super) fn classify_reply(text: &str) -> Option<LoginOutcome> {
    let text = strip_ansi(&strip_telnet(text)).to_ascii_lowercase();
    let last = |phrases: &[&str]| phrases.iter().filter_map(|phrase| text.rfind(phrase)).max();
    match (last(ACCEPTED), last(REFUSED)) {
        (None, None) => None,
        (accepted, refused) if accepted > refused => Some(LoginOutcome::Accepted),
        _ => Some(LoginOutcome::Refused),
    }
}

/// Removes telnet commands; one cut short by the end of `text` goes too.
fn strip_telnet(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(char) = chars.next() {
        if char != IAC {
            kept.push(char);
            continue;
        }
        match chars.next() {
            Some(WILL..=DONT) => {
                chars.next();
            }
            Some(SUBNEGOTIATION_START) => {
                while let Some(char) = chars.next() {
                    if char == IAC && chars.next() == Some(SUBNEGOTIATION_END) {
                        break;
                    }
                }
            }
            // Doubled, it stands for itself.
            Some(IAC) => kept.push(IAC),
            _ => {}
        }
    }
    kept
}

/// Removes ANSI escape sequences; one cut short by the end of `text` goes
/// too.
fn strip_ansi(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(char) = chars.next() {
        if char != ESCAPE {
            kept.push(char);
            continue;
        }
        match chars.next() {
            // Control sequence (colours, cursor): up to its final letter.
            Some('[') => {
                chars.find(|char| matches!(char, '@'..='~'));
            }
            // System command (window title): up to BEL or ESC \.
            Some(']') => {
                while let Some(char) = chars.next() {
                    if char == BELL {
                        break;
                    }
                    if char == ESCAPE {
                        chars.next();
                        break;
                    }
                }
            }
            // Character set and the like: one more char.
            Some(' '..='/') => {
                chars.next();
            }
            _ => {}
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logged_in_reply_is_accepted() {
        assert_eq!(
            classify_reply("Logged in as User 'vj'\r\n"),
            Some(LoginOutcome::Accepted)
        );
    }

    #[test]
    fn refusals_are_recognised_whatever_their_case() {
        for text in ["no login", "Login Failed!", "Error: WRONG PASSWORD\r\n"] {
            assert_eq!(classify_reply(text), Some(LoginOutcome::Refused), "{text}");
        }
    }

    #[test]
    fn anything_else_is_undecided() {
        for text in ["", "grandMA2 onPC\r\n[Channel]>", "Login \"vj\" \"x\"\r\n"] {
            assert_eq!(classify_reply(text), None, "{text}");
        }
    }

    #[test]
    fn the_last_outcome_counts() {
        assert_eq!(
            classify_reply("no login\r\nLogged in as vj"),
            Some(LoginOutcome::Accepted)
        );
        assert_eq!(
            classify_reply("Logged in as vj\r\nlogin failed"),
            Some(LoginOutcome::Refused)
        );
    }

    #[test]
    fn ansi_escapes_are_ignored() {
        for text in [
            "\u{1b}[32mLogged\u{1b}[0m in \u{1b}[1;4mas vj",
            "Logged \u{1b}]0;title\u{7}in as",
            "Logged \u{1b}]0;title\u{1b}\\in as",
            "Logged \u{1b}(Bin as",
        ] {
            assert_eq!(
                classify_reply(text),
                Some(LoginOutcome::Accepted),
                "{text:?}"
            );
        }
    }

    #[test]
    fn telnet_commands_are_ignored() {
        for text in [
            "\u{ff}\u{fb}\u{1}Logged in as",
            "Logged \u{ff}\u{fd}\u{3}in as",
            "Logged \u{ff}\u{f9}in as",
            "Logged \u{ff}\u{fa}\u{18}no login\u{ff}\u{f0}in as",
        ] {
            assert_eq!(
                classify_reply(text),
                Some(LoginOutcome::Accepted),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_reply_can_be_cut_anywhere() {
        let reply = b"\xff\xfb\x01\xc3\xa9 \x1b[31mLogged\xff\xfa\x18\x01\xff\xf0 in\x1b[0m as vj";
        for cut in 0..=reply.len() {
            let mut buffer = ReplyBuffer::default();
            let first = buffer.push(&reply[..cut]);
            assert_eq!(
                first.or(buffer.push(&reply[cut..])),
                Some(LoginOutcome::Accepted),
                "cut at {cut}"
            );
        }

        let mut buffer = ReplyBuffer::default();
        let outcomes: Vec<_> = reply
            .iter()
            .filter_map(|&byte| buffer.push(&[byte]))
            .collect();
        assert_eq!(outcomes.first(), Some(&LoginOutcome::Accepted));
    }

    #[test]
    fn the_kept_reply_is_bounded_and_still_decides() {
        let mut buffer = ReplyBuffer::default();
        for _ in 0..100 {
            assert_eq!(buffer.push(&[b'x'; 1000]), None);
            assert!(buffer.0.len() <= MAX_REPLY_LENGTH);
        }
        assert_eq!(buffer.push(b"login fai"), None);
        assert_eq!(buffer.push(b"led"), Some(LoginOutcome::Refused));
    }
}

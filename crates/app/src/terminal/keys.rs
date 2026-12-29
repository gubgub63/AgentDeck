//! What a key or a mouse gesture sends to the program in the terminal.

use alacritty_terminal::term::TermMode;
use gpui_kit::Keystroke;

/// Bytes of a key that is not plain text. `None`: the text it types, if any, comes through the
/// input method, so dead keys and Option characters work on every layout.
pub fn bytes(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = &key.modifiers;
    if m.platform {
        // What Terminal.app and iTerm send for these.
        return match key.key.as_str() {
            "left" => Some(vec![0x01]),
            "right" => Some(vec![0x05]),
            "backspace" => Some(vec![0x15]),
            _ => None,
        };
    }
    // AltGr is Control and Alt on Windows: what it types comes as text.
    if cfg!(windows) && m.control && m.alt && key.key_char.is_some() {
        return None;
    }
    // Alt and a letter is Escape then the letter. On the Mac, Option types characters.
    if cfg!(windows) && m.alt && !m.control {
        let mut chars = key.key.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && c.is_alphabetic()
        {
            let typed = key.key_char.clone().unwrap_or_else(|| if m.shift { c.to_uppercase().to_string() } else { c.to_string() });
            return Some([b"\x1b", typed.as_bytes()].concat());
        }
    }
    let with_escape = |bytes: &[u8]| if m.alt { [b"\x1b", bytes].concat() } else { bytes.to_vec() };
    // Shift 1, Option 2, Control 4, plus one: the way xterm counts them.
    let held = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let arrow = |letter: char| match held {
        1 if mode.contains(TermMode::APP_CURSOR) => format!("\x1bO{letter}").into_bytes(),
        1 => format!("\x1b[{letter}").into_bytes(),
        _ => format!("\x1b[1;{held}{letter}").into_bytes(),
    };
    let tilde = |code: u8| if held == 1 { format!("\x1b[{code}~") } else { format!("\x1b[{code};{held}~") }.into_bytes();
    let function = |letter: char| if held == 1 { format!("\x1bO{letter}") } else { format!("\x1b[1;{held}{letter}") }.into_bytes();
    Some(match key.key.as_str() {
        "enter" => with_escape(b"\r"),
        "tab" if m.shift => b"\x1b[Z".to_vec(),
        "tab" => with_escape(b"\t"),
        "escape" => with_escape(b"\x1b"),
        "backspace" if m.control => vec![0x08],
        "backspace" => with_escape(b"\x7f"),
        // One word at a time, as in every other terminal of the Mac.
        "left" if held == 3 => b"\x1bb".to_vec(),
        "right" if held == 3 => b"\x1bf".to_vec(),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        "home" => arrow('H'),
        "end" => arrow('F'),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "space" if m.control => vec![0],
        name if m.control => {
            let mut chars = name.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else { return None };
            let byte = match c.to_ascii_lowercase() {
                c @ ('a'..='z' | '[' | '\\' | ']' | '^' | '_') => c as u8 & 0x1f,
                '@' | '2' => 0,
                '/' => 0x1f,
                _ => return None,
            };
            with_escape(&[byte])
        }
        _ => return None,
    })
}

/// Text from the clipboard. A program that asked for it is told where the paste starts and ends.
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // An escape in the text could close the paste early and run what follows.
        let text = text.replace('\x1b', "");
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// A mouse event for a program that follows the mouse. Column and row start at 0.
pub fn mouse(button: u8, column: usize, row: usize, pressed: bool) -> Vec<u8> {
    format!("\x1b[<{button};{};{}{}", column + 1, row + 1, if pressed { 'M' } else { 'm' }).into_bytes()
}

/// The web address around character `at` of `line`.
pub fn link_at(line: &str, at: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let part = |c: char| !c.is_whitespace() && !c.is_control() && !matches!(c, '"' | '\'' | '<' | '>' | '`' | '│' | '┃');
    if !chars.get(at).copied().is_some_and(part) {
        return None;
    }
    let start = (0..=at).rev().take_while(|i| part(chars[*i])).last()?;
    let word: String = chars[start..].iter().take_while(|c| part(**c)).collect();
    let from = word.find("https://").or_else(|| word.find("http://"))?;
    let mut url = word[from..].trim_end_matches(['.', ',', ';', ':', '!', '?']);
    while url.ends_with(')') && url.matches(')').count() > url.matches('(').count() {
        url = &url[..url.len() - 1];
    }
    // The click must be on the address, not on what is stuck to it.
    let first = start + word[..from].chars().count();
    (first..first + url.chars().count()).contains(&at).then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::{bytes, link_at, mouse, paste};
    use alacritty_terminal::term::TermMode;
    use gpui_kit::Keystroke;

    fn sent(key: &'static str, mode: TermMode) -> Option<String> {
        bytes(&Keystroke::parse(key).unwrap(), mode).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn keys_send_what_terminals_send() {
        let plain = TermMode::NONE;
        for (key, expected) in [
            ("enter", "\r"),
            ("shift-tab", "\x1b[Z"),
            ("ctrl-c", "\x03"),
            ("ctrl-[", "\x1b"),
            ("up", "\x1b[A"),
            ("shift-up", "\x1b[1;2A"),
            ("alt-left", "\x1bb"),
            ("alt-backspace", "\x1b\x7f"),
            ("cmd-left", "\x01"),
            ("pagedown", "\x1b[6~"),
            ("f1", "\x1bOP"),
        ] {
            assert_eq!(sent(key, plain).as_deref(), Some(expected), "{key}");
        }
        assert_eq!(sent("up", TermMode::APP_CURSOR).as_deref(), Some("\x1bOA"));
        // Text, and the shortcuts of the app, are not for this function.
        for key in ["a", "shift-a", "alt-5", "cmd-k", "cmd-c"] {
            assert_eq!(sent(key, plain), None, "{key}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn alt_and_a_letter_send_escape_then_the_letter() {
        assert_eq!(sent("alt-b", TermMode::NONE).as_deref(), Some("\x1bb"));
        assert_eq!(sent("alt-shift-f", TermMode::NONE).as_deref(), Some("\x1bF"));
        assert_eq!(sent("alt-5", TermMode::NONE), None);
        // AltGr: the text comes through the input method.
        let mut at = Keystroke::parse("ctrl-alt-e").unwrap();
        at.key_char = Some("€".into());
        assert_eq!(bytes(&at, TermMode::NONE), None);
    }

    #[test]
    fn a_paste_cannot_break_out_of_its_marks() {
        assert_eq!(paste("a\nb", TermMode::NONE), b"a\rb");
        assert_eq!(paste("a\x1b[201~rm\n", TermMode::BRACKETED_PASTE), b"\x1b[200~a[201~rm\n\x1b[201~");
    }

    #[test]
    fn mouse_counts_from_one() {
        assert_eq!(mouse(0, 0, 4, true), b"\x1b[<0;1;5M");
        assert_eq!(mouse(0, 0, 4, false), b"\x1b[<0;1;5m");
    }

    #[test]
    fn finds_the_address_under_the_pointer() {
        let line = "  Local: http://localhost:5173/ (voir https://a.fr/x_(y)).";
        assert_eq!(link_at(line, 12).as_deref(), Some("http://localhost:5173/"));
        assert_eq!(link_at(line, 45).as_deref(), Some("https://a.fr/x_(y)"));
        assert_eq!(link_at(line, 3), None);
        assert_eq!(link_at(line, 500), None);
    }
}

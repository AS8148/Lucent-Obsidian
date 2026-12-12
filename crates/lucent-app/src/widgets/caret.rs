//! Caret and selection of a one-line text field, over the `String` each field already keeps: what an HTML input
//! does with arrows, Shift+arrows, Home / End, Delete, Ctrl+A and Ctrl+C / X / V. A press in the field places the
//! caret and a drag selects (`Ui::edit_line`).

use super::ui::KeyIn;

/// Positions are char indices into the field's text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Caret {
    pub(crate) at: usize,
    /// The other end of the selection.
    pub(crate) anchor: Option<usize>,
    /// The text's length (chars) after the last edit made here. Text changed by its owner (cleared, refilled, another
    /// field focused) no longer matches it, and the caret goes to the end; an owner that swaps in text of the same
    /// length starts a new `Caret`.
    len: usize,
}

impl Default for Caret {
    /// At the end of whatever text it meets first.
    fn default() -> Caret {
        Caret { at: 0, anchor: None, len: usize::MAX }
    }
}

impl Caret {
    pub(crate) fn sync(&mut self, text: &str) {
        let n = text.chars().count();
        if n != self.len || self.at > n {
            *self = Caret { at: n, anchor: None, len: n };
        }
    }

    /// The selected chars, ordered, when the selection is not empty.
    pub fn selection(&self) -> Option<(usize, usize)> {
        self.anchor.filter(|&a| a != self.at).map(|a| (a.min(self.at), a.max(self.at)))
    }

    /// Applies an editing key to `text`; false for a key fields do not edit with (Enter, Escape, Up, Tab…).
    /// Left / Right / Home move the caret: a field that uses them for something else handles them first.
    pub fn key(&mut self, text: &mut String, k: &KeyIn) -> bool {
        self.sync(text);
        let n = self.len;
        // Arrows move on screen: in right-to-left text, Left goes forward.
        let rtl = is_rtl(text);
        let (left, right) = (self.at.saturating_sub(1), (self.at + 1).min(n));
        let (back, fwd) = if rtl { (right, left) } else { (left, right) };
        match k {
            KeyIn::Text(t) => self.replace(text, &t.replace(['\r', '\n', '\t'], " ")),
            KeyIn::Backspace => {
                if self.selection().is_none() {
                    self.anchor = Some(left);
                }
                self.replace(text, "");
            }
            KeyIn::Delete => {
                if self.selection().is_none() {
                    self.anchor = Some(right);
                }
                self.replace(text, "");
            }
            // With a selection, an arrow collapses it to the side it points to.
            KeyIn::Left | KeyIn::Right => {
                let to_back = (*k == KeyIn::Left) != rtl;
                let to = match self.selection() {
                    Some((a, b)) => {
                        if to_back {
                            a
                        } else {
                            b
                        }
                    }
                    None if *k == KeyIn::Left => back,
                    None => fwd,
                };
                self.go(to, false);
            }
            KeyIn::SelLeft => self.go(back, true),
            KeyIn::SelRight => self.go(fwd, true),
            KeyIn::Home => self.go(0, false),
            KeyIn::End => self.go(n, false),
            KeyIn::SelHome => self.go(0, true),
            KeyIn::SelEnd => self.go(n, true),
            KeyIn::WordLeft | KeyIn::WordRight | KeyIn::SelWordLeft | KeyIn::SelWordRight => {
                let to_back = matches!(k, KeyIn::WordLeft | KeyIn::SelWordLeft) != rtl;
                let selecting = matches!(k, KeyIn::SelWordLeft | KeyIn::SelWordRight);
                let to = match self.selection().filter(|_| !selecting) {
                    // Without Shift the jump collapses a selection to the edge it points at, as a plain arrow does.
                    Some((a, b)) => {
                        if to_back {
                            a
                        } else {
                            b
                        }
                    }
                    None => {
                        if to_back {
                            word_back(text, self.at)
                        } else {
                            word_forward(text, self.at)
                        }
                    }
                };
                self.go(to, selecting);
            }
            KeyIn::DeleteWordBack | KeyIn::DeleteWordForward => {
                if self.selection().is_none() {
                    self.anchor = Some(if *k == KeyIn::DeleteWordBack { word_back(text, self.at) } else { word_forward(text, self.at) });
                }
                self.replace(text, "");
            }
            KeyIn::SelectAll => {
                self.anchor = Some(0);
                self.at = n;
            }
            KeyIn::Copy | KeyIn::Cut => {
                let Some((a, b)) = self.selection() else { return true };
                crate::overlay::set_clipboard_text(&text[byte(text, a)..byte(text, b)]);
                if *k == KeyIn::Cut {
                    self.replace(text, "");
                }
            }
            _ => return false,
        }
        true
    }

    /// A press at char `i` (`extend`: the drag of that press, the selection runs from where it started).
    pub(crate) fn point(&mut self, i: usize, extend: bool) {
        if !extend {
            self.anchor = Some(i);
        }
        self.at = i;
    }

    /// Types `with` at the caret (over the selection), newlines kept: the multi-line Quick Notes editor.
    pub(crate) fn insert(&mut self, text: &mut String, with: &str) {
        self.sync(text);
        self.replace(text, with);
    }

    /// Moves the caret to char `to` (`select`: the selection follows).
    pub(crate) fn move_to(&mut self, text: &str, to: usize, select: bool) {
        self.sync(text);
        self.go(to.min(self.len), select);
    }

    fn go(&mut self, to: usize, select: bool) {
        if select {
            self.anchor.get_or_insert(self.at);
        } else {
            self.anchor = None;
        }
        self.at = to;
    }

    fn replace(&mut self, text: &mut String, with: &str) {
        let (a, b) = self.selection().unwrap_or((self.at, self.at));
        text.replace_range(byte(text, a)..byte(text, b), with);
        self.at = a + with.chars().count();
        self.anchor = None;
        self.len = text.chars().count();
    }
}

/// Start of the word before char `at` (spaces before it skipped), as Ctrl+Left / Ctrl+Backspace go.
fn word_back(text: &str, at: usize) -> usize {
    let c: Vec<char> = text.chars().collect();
    let mut i = at.min(c.len());
    while i > 0 && !c[i - 1].is_alphanumeric() {
        i -= 1;
    }
    while i > 0 && c[i - 1].is_alphanumeric() {
        i -= 1;
    }
    i
}

/// End of the word after char `at` (spaces after it skipped), as Ctrl+Right / Ctrl+Delete go.
fn word_forward(text: &str, at: usize) -> usize {
    let c: Vec<char> = text.chars().collect();
    let mut i = at.min(c.len());
    while i < c.len() && !c[i].is_alphanumeric() {
        i += 1;
    }
    while i < c.len() && c[i].is_alphanumeric() {
        i += 1;
    }
    i
}

/// Chars where the line holding char `at` starts and ends (its `\n` excluded).
pub(crate) fn line_bounds(text: &str, at: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let at = at.min(chars.len());
    let start = chars[..at].iter().rposition(|&c| c == '\n').map_or(0, |i| i + 1);
    let end = chars[at..].iter().position(|&c| c == '\n').map_or(chars.len(), |i| at + i);
    (start, end)
}

/// Char `at` moved one line up (`down` false) or down, at the same column or the end of a shorter line.
pub(crate) fn vertical(text: &str, at: usize, down: bool) -> usize {
    let (start, end) = line_bounds(text, at);
    let col = at.min(end) - start;
    if down {
        if end >= text.chars().count() {
            return end;
        }
        let (s, e) = line_bounds(text, end + 1);
        (s + col).min(e)
    } else {
        if start == 0 {
            return 0;
        }
        let (s, e) = line_bounds(text, start - 1);
        (s + col).min(e)
    }
}

/// Byte offset of char `i` (the end past the last char).
pub(crate) fn byte(text: &str, i: usize) -> usize {
    text.char_indices().nth(i).map_or(text.len(), |(b, _)| b)
}

/// The first strong letter is Arabic, Persian or Hebrew (bidi paragraph direction, as cosmic-text sets the line).
pub(crate) fn is_rtl(text: &str) -> bool {
    text.chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(|c| matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, keys: &[KeyIn]) -> (String, Caret) {
        let mut s = text.to_string();
        let mut c = Caret::default();
        for k in keys {
            c.key(&mut s, k);
        }
        (s, c)
    }

    fn t(s: &str) -> KeyIn {
        KeyIn::Text(s.into())
    }

    #[test]
    fn lines_move_up_and_down_by_column() {
        let s = "abc\nd\nefgh";
        assert_eq!(line_bounds(s, 0), (0, 3));
        assert_eq!(line_bounds(s, 4), (4, 5));
        assert_eq!(line_bounds(s, 9), (6, 10));
        assert_eq!(vertical(s, 2, true), 5, "a shorter line: its end");
        assert_eq!(vertical(s, 5, true), 7);
        assert_eq!(vertical(s, 8, false), 5);
        assert_eq!(vertical(s, 1, false), 0);
        assert_eq!(vertical(s, 7, true), 10);
        let (mut t, mut c) = (s.to_string(), Caret::default());
        c.move_to(&t, 3, false);
        c.insert(&mut t, "\nX");
        assert_eq!((t.as_str(), c.at), ("abc\nX\nd\nefgh", 5));
    }

    #[test]
    fn types_and_deletes_at_the_caret() {
        // Starts at the end.
        assert_eq!(run("cpu", &[t("s")]).0, "cpus");
        assert_eq!(run("cpu", &[KeyIn::Left, KeyIn::Left, t("x")]).0, "cxpu");
        assert_eq!(run("cpu", &[KeyIn::Home, KeyIn::Delete]).0, "pu");
        assert_eq!(run("cpu", &[KeyIn::Home, KeyIn::Backspace]).0, "cpu");
        assert_eq!(run("cpu", &[KeyIn::Left, KeyIn::Backspace]).0, "cu");
        assert_eq!(run("é漢字", &[KeyIn::Left, KeyIn::Backspace]).0, "é字");
        assert_eq!(run("a", &[t("b\nc")]).0, "ab c");
    }

    #[test]
    fn select_all_then_type_replaces() {
        assert_eq!(run("musc", &[KeyIn::SelectAll, t("cpu")]).0, "cpu");
        assert_eq!(run("musc", &[KeyIn::SelectAll, KeyIn::Backspace]).0, "");
        // Whole words, Cyrillic included.
        assert_eq!(run("Поиск приложений", &[KeyIn::DeleteWordBack]).0, "Поиск ");
        assert_eq!(run("open file now", &[KeyIn::WordLeft, KeyIn::DeleteWordBack]).0, "open now");
        assert_eq!(run("open file", &[KeyIn::SelWordLeft, t("x")]).0, "open x");
        assert_eq!(run("ab cd", &[KeyIn::Home, KeyIn::DeleteWordForward]).0, " cd");
        let (s, c) = run("hello", &[KeyIn::SelLeft, KeyIn::SelLeft]);
        assert_eq!((s.as_str(), c.selection()), ("hello", Some((3, 5))));
        assert_eq!(run("hello", &[KeyIn::Home, KeyIn::SelEnd, t("x")]).0, "x");
        // An arrow collapses the selection to its side.
        let (_, c) = run("hello", &[KeyIn::SelectAll, KeyIn::Left]);
        assert_eq!((c.at, c.selection()), (0, None));
        // So does Ctrl+arrow: it collapses to the selection's edge instead of jumping from the caret's end.
        let sel_2_to_8 = [
            KeyIn::Home,
            KeyIn::Right,
            KeyIn::Right,
            KeyIn::SelRight,
            KeyIn::SelRight,
            KeyIn::SelRight,
            KeyIn::SelRight,
            KeyIn::SelRight,
            KeyIn::SelRight,
        ];
        let (_, c) = run("open file now", &[sel_2_to_8.as_slice(), &[KeyIn::WordLeft]].concat());
        assert_eq!((c.at, c.selection()), (2, None));
        let (_, c) = run("open file now", &[sel_2_to_8.as_slice(), &[KeyIn::WordRight]].concat());
        assert_eq!((c.at, c.selection()), (8, None));
        // Shift keeps the selection and grows it by a word.
        let (_, c) = run("open file now", &[KeyIn::Home, KeyIn::Right, KeyIn::Right, KeyIn::SelWordRight]);
        assert_eq!((c.at, c.selection()), (4, Some((2, 4))));
    }

    #[test]
    fn arrows_follow_the_screen_in_arabic() {
        // Left moves forward (towards the end) in right-to-left text.
        let (_, c) = run("سلام", &[KeyIn::Home, KeyIn::Left]);
        assert_eq!(c.at, 1);
        assert!(is_rtl("سلام") && is_rtl("12 سلام") && !is_rtl("cpu") && !is_rtl(""));
    }

    #[test]
    fn text_changed_by_its_owner_puts_the_caret_at_the_end() {
        let mut s = "abc".to_string();
        let mut c = Caret::default();
        c.key(&mut s, &KeyIn::Home);
        s.clear();
        s.push_str("wxyz");
        c.key(&mut s, &t("!"));
        assert_eq!(s, "wxyz!");
    }
}

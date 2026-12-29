//! A tiny single-line text buffer used for rename, address bar, search and dialogs.
//! Indices are in chars. `anchor..caret` is the selection (caret is the moving end).

#[derive(Clone, Default)]
pub struct TextBuf {
    pub text: String,
    pub anchor: usize,
    pub caret: usize,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharKind {
    Word,
    Space,
    Other,
}

fn char_kind(c: char) -> CharKind {
    if is_word(c) {
        CharKind::Word
    } else if c.is_whitespace() {
        CharKind::Space
    } else {
        CharKind::Other
    }
}

impl TextBuf {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let n = text.chars().count();
        Self { text, anchor: n, caret: n }
    }

    pub fn with_selection(text: impl Into<String>, start: usize, end: usize) -> Self {
        let mut t = Self::new(text);
        let n = t.text.chars().count();
        t.anchor = start.min(n);
        t.caret = end.min(n);
        t
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn byte(&self, ci: usize) -> usize {
        self.text.char_indices().nth(ci).map(|(i, _)| i).unwrap_or(self.text.len())
    }

    pub fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.caret), self.anchor.max(self.caret))
    }

    pub fn has_selection(&self) -> bool {
        self.anchor != self.caret
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.len();
    }

    pub fn select_word_at(&mut self, caret: usize) {
        let chars: Vec<char> = self.text.chars().collect();
        let n = chars.len();
        if n == 0 {
            self.anchor = 0;
            self.caret = 0;
            return;
        }
        let mut i = caret.min(n);
        if i == n {
            i -= 1;
        }
        let kind = char_kind(chars[i]);
        let mut start = i;
        while start > 0 && char_kind(chars[start - 1]) == kind {
            start -= 1;
        }
        let mut end = i + 1;
        while end < n && char_kind(chars[end]) == kind {
            end += 1;
        }
        self.anchor = start;
        self.caret = end;
    }

    fn delete_selection(&mut self) -> bool {
        if !self.has_selection() {
            return false;
        }
        let (s, e) = self.range();
        let (bs, be) = (self.byte(s), self.byte(e));
        self.text.replace_range(bs..be, "");
        self.anchor = s;
        self.caret = s;
        true
    }

    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        let b = self.byte(self.caret);
        self.text.insert_str(b, s);
        self.caret += s.chars().count();
        self.anchor = self.caret;
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() || self.caret == 0 {
            return;
        }
        let (bs, be) = (self.byte(self.caret - 1), self.byte(self.caret));
        self.text.replace_range(bs..be, "");
        self.caret -= 1;
        self.anchor = self.caret;
    }

    pub fn delete(&mut self) {
        if self.delete_selection() || self.caret >= self.len() {
            return;
        }
        let (bs, be) = (self.byte(self.caret), self.byte(self.caret + 1));
        self.text.replace_range(bs..be, "");
        self.anchor = self.caret;
    }

    pub fn set_caret(&mut self, caret: usize, extend: bool) {
        self.caret = caret.min(self.len());
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn selected_text(&self) -> String {
        let (s, e) = self.range();
        self.text[self.byte(s)..self.byte(e)].to_string()
    }

    pub fn clipboard_text(&self) -> String {
        if self.has_selection() {
            self.selected_text()
        } else {
            self.text.clone()
        }
    }

    pub fn cut(&mut self) -> String {
        let text = self.clipboard_text();
        if self.has_selection() {
            self.insert("");
        } else {
            self.text.clear();
            self.caret = 0;
            self.anchor = 0;
        }
        text
    }

    fn word_boundary_left(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.caret;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        if i == 0 {
            return 0;
        }
        let kind = char_kind(chars[i - 1]);
        while i > 0 && char_kind(chars[i - 1]) == kind {
            i -= 1;
        }
        i
    }

    fn word_boundary_right(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.caret;
        if i < chars.len() {
            let kind = char_kind(chars[i]);
            while i < chars.len() && char_kind(chars[i]) == kind {
                i += 1;
            }
        }
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        i
    }

    pub fn word_left(&mut self, extend: bool) {
        if !extend && self.has_selection() {
            self.caret = self.range().0;
        } else {
            self.caret = self.word_boundary_left();
        }
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn word_right(&mut self, extend: bool) {
        if !extend && self.has_selection() {
            self.caret = self.range().1;
        } else {
            self.caret = self.word_boundary_right();
        }
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn left(&mut self, extend: bool) {
        if !extend && self.has_selection() {
            self.caret = self.range().0;
        } else {
            self.caret = self.caret.saturating_sub(1);
        }
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn right(&mut self, extend: bool) {
        if !extend && self.has_selection() {
            self.caret = self.range().1;
        } else {
            self.caret = (self.caret + 1).min(self.len());
        }
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn home(&mut self, extend: bool) {
        self.caret = 0;
        if !extend {
            self.anchor = 0;
        }
    }

    pub fn end(&mut self, extend: bool) {
        self.caret = self.len();
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// (before selection, selection, after selection) for rendering.
    pub fn parts(&self) -> (String, String, String) {
        let (s, e) = self.range();
        let (bs, be) = (self.byte(s), self.byte(e));
        (self.text[..bs].to_string(), self.text[bs..be].to_string(), self.text[be..].to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_caret_drag_select_and_cut() {
        let mut buf = TextBuf::new("alpha beta");
        buf.set_caret(6, false);
        assert_eq!(buf.caret, 6);
        buf.set_caret(10, true);
        assert_eq!(buf.selected_text(), "beta");
        assert_eq!(buf.cut(), "beta");
        assert_eq!(buf.text, "alpha ");
        assert!(!buf.has_selection());
    }

    #[test]
    fn word_jumps_stop_on_punctuation() {
        let mut buf = TextBuf::new("notes-final.txt");
        buf.home(false);
        buf.word_right(false);
        assert_eq!(buf.caret, 5);
        buf.word_right(false);
        assert_eq!(buf.caret, 6);
        buf.word_right(true);
        assert_eq!(buf.selected_text(), "final");
        buf.word_left(false);
        assert_eq!(buf.caret, 6);
    }

    #[test]
    fn double_click_selects_the_word_under_the_caret() {
        let mut buf = TextBuf::new("alpha beta");
        buf.select_word_at(7);
        assert_eq!(buf.selected_text(), "beta");
        buf.select_all();
        assert_eq!(buf.clipboard_text(), "alpha beta");
    }
}

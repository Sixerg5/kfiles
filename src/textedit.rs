//! A tiny single-line text buffer used for rename, address bar and search.
//! Indices are in chars. `anchor..caret` is the selection (caret is the moving end).

#[derive(Clone, Default)]
pub struct TextBuf {
    pub text: String,
    pub anchor: usize,
    pub caret: usize,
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

    fn word_boundary_left(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.caret;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    fn word_boundary_right(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.caret;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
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

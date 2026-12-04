//! 打った文字の覚え（文字の入力をきっかけにするキー割り当て `Typed:` / `TypedEnd:` に使う）。
//!
//! キーボードフックが、押されたキーから作った文字を [`TypedBuffer::push`] で足していき、
//! 覚えている文字の終わりが、きっかけの文字と同じになったかを [`TypedBuffer::matches`] で調べる。
//! 覚えるのは直近の [`CAPACITY`] 文字だけ（きっかけの文字の上限と同じ）。
//!
//! フックの中で使うので、文字を足すたびにメモリを確保しないよう、固定の大きさの輪にしている。
//! Win32 API に触れないので、Linux 上でもテストを実行して確かめられる。

/// 覚えておく文字数（[`crate::hotkey_rules::MAX_TYPED_CHARS`] と同じ）。
pub const CAPACITY: usize = 32;

/// 直近に打った文字（古いものから順に、最大 [`CAPACITY`] 文字）。
#[derive(Debug, Clone)]
pub struct TypedBuffer {
    chars: [char; CAPACITY],
    /// 次に書く位置。
    head: usize,
    /// 覚えている文字数。
    len: usize,
}

impl Default for TypedBuffer {
    fn default() -> Self {
        TypedBuffer {
            chars: ['\0'; CAPACITY],
            head: 0,
            len: 0,
        }
    }
}

impl TypedBuffer {
    /// 1 文字足す（いっぱいなら、いちばん古い文字を捨てる）。
    pub fn push(&mut self, c: char) {
        self.chars[self.head] = c;
        self.head = (self.head + 1) % CAPACITY;
        self.len = (self.len + 1).min(CAPACITY);
    }

    /// すべて忘れる。
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// 最後の 1 文字を消す（Backspace）。
    pub fn backspace(&mut self) {
        if self.len > 0 {
            self.head = (self.head + CAPACITY - 1) % CAPACITY;
            self.len -= 1;
        }
    }

    /// 覚えている文字数。
    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.len
    }

    /// 終わりから数えて `back` 番目（0 が最後）の文字。
    fn nth_from_end(&self, back: usize) -> Option<char> {
        (back < self.len).then(|| self.chars[(self.head + CAPACITY - 1 - back) % CAPACITY])
    }

    /// 覚えている文字の終わりが `text` と同じか（大文字小文字を区別する）。
    pub fn ends_with(&self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        text.chars()
            .rev()
            .enumerate()
            .all(|(back, c)| self.nth_from_end(back) == Some(c))
    }

    /// 当てはまるきっかけを探す。`entries` は（きっかけの文字, 区切りのキーで決めるか）の並び。
    /// `on_terminator` と同じ種類のうち、文字が覚えている文字の終わりと同じものを選ぶ。
    /// いくつも当てはまるときは、文字の長いほうを（同じ長さなら先のほうを）選ぶ。
    ///
    /// `allow` は、文字が当てはまったものについてだけ呼ぶ（そのアプリで効くかなど、手間の
    /// かかる確かめは、ここで行う）。偽を返したものは選ばない。
    pub fn matches<S: AsRef<str>>(
        &self,
        entries: &[(S, bool)],
        on_terminator: bool,
        mut allow: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        let mut best: Option<(usize, usize)> = None;
        for (index, (text, terminator)) in entries.iter().enumerate() {
            if *terminator != on_terminator {
                continue;
            }
            let text = text.as_ref();
            let count = text.chars().count();
            if best.is_some_and(|(_, len)| len >= count) {
                continue;
            }
            if self.ends_with(text) && allow(index) {
                best = Some((index, count));
            }
        }
        best.map(|(index, _)| index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> TypedBuffer {
        let mut b = TypedBuffer::default();
        for c in text.chars() {
            b.push(c);
        }
        b
    }

    #[test]
    fn suffix_matches() {
        let b = typed("I said btw");
        assert!(b.ends_with("btw"));
        assert!(b.ends_with(" btw"));
        assert!(!b.ends_with("BTW"));
        assert!(!b.ends_with("bt"));
        assert!(!b.ends_with(""));
        assert!(!b.ends_with("xI said btw"));
    }

    #[test]
    fn ring_keeps_last_32_chars() {
        let mut b = TypedBuffer::default();
        for _ in 0..10 {
            b.push('x');
        }
        let tail = "abcdefghijklmnopqrstuvwxyz012345";
        assert_eq!(tail.chars().count(), 32);
        for c in tail.chars() {
            b.push(c);
        }
        assert_eq!(b.count(), 32);
        assert!(b.ends_with(tail));
        assert!(!b.ends_with(&format!("x{tail}")));
    }

    #[test]
    fn backspace_and_clear() {
        let mut b = typed("btwx");
        assert!(!b.ends_with("btw"));
        b.backspace();
        assert!(b.ends_with("btw"));
        b.clear();
        assert_eq!(b.count(), 0);
        assert!(!b.ends_with("w"));
        b.backspace();
        assert_eq!(b.count(), 0);
        b.push('a');
        assert!(b.ends_with("a"));
    }

    #[test]
    fn backspace_after_wraparound() {
        let mut b = TypedBuffer::default();
        for c in "0123456789012345678901234567890123".chars() {
            b.push(c);
        }
        b.backspace();
        b.backspace();
        assert!(b.ends_with("01"));
        b.push('z');
        assert!(b.ends_with("01z"));
    }

    #[test]
    fn longest_match_first_and_kind_filter() {
        let entries = [("btw", false), ("y btw", false), ("btw", true), ("abc", false)];
        let b = typed("may btw");
        assert_eq!(b.matches(&entries, false, |_| true), Some(1));
        assert_eq!(b.matches(&entries, true, |_| true), Some(2));
        // 長いほうが使えないなら、短いほう。
        assert_eq!(b.matches(&entries, false, |i| i != 1), Some(0));
        assert_eq!(b.matches(&entries, false, |_| false), None);
        assert_eq!(typed("abc").matches(&entries, true, |_| true), None);
    }

    #[test]
    fn allow_is_called_only_for_text_matches() {
        let entries = [("btw", false), ("zzz", false)];
        let mut asked = Vec::new();
        typed("btw").matches(&entries, false, |i| {
            asked.push(i);
            true
        });
        assert_eq!(asked, vec![0]);
    }

    #[test]
    fn non_ascii_text() {
        let entries = [("あいう", false)];
        assert_eq!(typed("xあいう").matches(&entries, false, |_| true), Some(0));
        assert_eq!(typed("あいえ").matches(&entries, false, |_| true), None);
    }
}

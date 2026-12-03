//! Fast token estimation.
//!
//! Exact tokenizers cost tens of milliseconds to load, which is too slow for
//! a hook that runs before every shell command. This estimator mimics how
//! BPE tokenizers split code and logs (words, digit groups, punctuation,
//! newlines) and lands within roughly 10-15% of real counts on typical
//! terminal output. Numbers are always shown as estimates ("~").

pub fn estimate(text: &str) -> usize {
    let mut tokens = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphabetic() {
            let mut len: usize = 1;
            while chars.peek().is_some_and(|n| n.is_alphabetic()) {
                chars.next();
                len += 1;
            }
            // Common words are one token; long identifiers split every ~5 chars.
            tokens += 1 + len.saturating_sub(1) / 5;
        } else if c.is_ascii_digit() {
            let mut len: usize = 1;
            while chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                chars.next();
                len += 1;
            }
            tokens += len.div_ceil(3);
        } else if c == '\n' {
            tokens += 1;
        } else if c.is_whitespace() {
            // Single spaces merge into the next word; indentation runs are ~1 token.
            let mut len: usize = 1;
            while chars.peek().is_some_and(|n| *n == ' ' || *n == '\t') {
                chars.next();
                len += 1;
            }
            if len > 1 {
                tokens += 1;
            }
        } else if c.is_ascii_punctuation() {
            // Runs of the same symbol ("-----", "====") compress well.
            let mut len: usize = 1;
            while chars.peek() == Some(&c) {
                chars.next();
                len += 1;
            }
            tokens += len.div_ceil(4);
        } else {
            // Non-ASCII symbols and emoji: usually 1-2 tokens each.
            tokens += 2;
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::estimate;

    #[test]
    fn rough_magnitudes() {
        assert_eq!(estimate(""), 0);
        assert_eq!(estimate("hello world"), 2);
        assert!(estimate("On branch main\nYour branch is up to date with 'origin/main'.\n") < 25);
        assert_eq!(estimate("----------------"), 4);
    }
}

//! Minimal, conservative shell-command analysis.
//!
//! Distill only rewrites commands it fully understands. Anything with pipes,
//! redirections, subshells, command substitution, background jobs or `sudo`
//! is left untouched, because the user (or agent) is already shaping the
//! output themselves, or because wrapping could change behaviour.

/// The result of analysing a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Analysis {
    /// Words of the command that produces the output (the last segment of a
    /// `cd dir && cmd` chain), with leading `VAR=value` assignments removed
    /// and quotes resolved.
    pub words: Vec<String>,
    /// Environment assignments that prefixed the command (`FOO=1 cargo test`).
    pub env: Vec<(String, String)>,
}

impl Analysis {
    /// The program name without its directory (`/usr/bin/git` -> `git`).
    pub fn program(&self) -> &str {
        self.words
            .first()
            .map(|w| w.rsplit('/').next().unwrap_or(w))
            .unwrap_or("")
    }
}

/// Analyse `cmd`. Returns `None` when the command is not a plain command
/// (optionally preceded by `cd <dir> &&`), meaning Distill must not touch it.
pub fn analyze(cmd: &str) -> Option<Analysis> {
    let segments = split_top_level(cmd)?;
    let (last, prefix) = segments.split_last()?;
    // Every segment before the last must be a plain `cd <dir>`.
    for seg in prefix {
        let w = words(seg)?;
        if w.len() != 2 || w[0] != "cd" {
            return None;
        }
    }
    let mut w = words(last)?;
    let mut env = Vec::new();
    while let Some(first) = w.first() {
        match env_assignment(first) {
            Some(kv) => {
                env.push(kv);
                w.remove(0);
            }
            None => break,
        }
    }
    if w.is_empty() {
        return None;
    }
    let a = Analysis { words: w, env };
    if matches!(a.program(), "sudo" | "doas" | "exec" | "eval" | "source" | "." | "distill") {
        return None;
    }
    Some(a)
}

/// Split on top-level `&&`. Returns `None` if any other shell control or
/// redirection operator appears outside quotes.
fn split_top_level(cmd: &str) -> Option<Vec<String>> {
    let mut segments = Vec::new();
    let mut cur = String::new();
    let mut chars = cmd.trim().chars().peekable();
    let (mut sq, mut dq) = (false, false);
    while let Some(c) = chars.next() {
        if sq {
            cur.push(c);
            if c == '\'' {
                sq = false;
            }
            continue;
        }
        if dq {
            cur.push(c);
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                }
                '"' => dq = false,
                '`' => return None,
                '$' if chars.peek() == Some(&'(') => return None,
                _ => {}
            }
            continue;
        }
        match c {
            '\'' => {
                sq = true;
                cur.push(c);
            }
            '"' => {
                dq = true;
                cur.push(c);
            }
            '\\' => {
                cur.push(c);
                match chars.next() {
                    Some('\n') | None => return None,
                    Some(n) => cur.push(n),
                }
            }
            '&' => {
                if chars.peek() == Some(&'&') {
                    chars.next();
                    segments.push(std::mem::take(&mut cur));
                } else {
                    return None;
                }
            }
            '|' | ';' | '<' | '>' | '(' | ')' | '`' | '\n' | '{' | '}' => return None,
            '$' if chars.peek() == Some(&'(') => return None,
            '#' if cur.is_empty() || cur.ends_with(char::is_whitespace) => return None,
            _ => cur.push(c),
        }
    }
    if sq || dq {
        return None;
    }
    segments.push(cur);
    if segments.iter().any(|s| s.trim().is_empty()) {
        return None;
    }
    Some(segments)
}

/// Split one segment into words, resolving quotes and backslashes.
/// Returns `None` on anything we do not model (globs are kept literally,
/// which is fine because we only use words for matching).
fn words(seg: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = seg.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        ch => cur.push(ch),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => cur.push(chars.next()?),
                        ch => cur.push(ch),
                    }
                }
            }
            '\\' => {
                in_word = true;
                cur.push(chars.next()?);
            }
            ch => {
                in_word = true;
                cur.push(ch);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Some(out)
}

fn env_assignment(word: &str) -> Option<(String, String)> {
    let (k, v) = word.split_once('=')?;
    let mut chars = k.chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some((k.to_string(), v.to_string()))
}

/// Quote a string for POSIX `sh` using single quotes.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prog(cmd: &str) -> Option<String> {
        analyze(cmd).map(|a| a.words.join(" "))
    }

    #[test]
    fn plain_commands() {
        assert_eq!(prog("git status").as_deref(), Some("git status"));
        assert_eq!(prog("  cargo test --all  ").as_deref(), Some("cargo test --all"));
        assert_eq!(prog("rg 'foo bar' src").as_deref(), Some("rg foo bar src"));
        assert_eq!(prog(r#"grep -n "a\"b" x"#).as_deref(), Some(r#"grep -n a"b x"#));
    }

    #[test]
    fn env_and_cd_prefixes() {
        let a = analyze("RUST_LOG=debug cargo test").unwrap();
        assert_eq!(a.program(), "cargo");
        assert_eq!(a.env, vec![("RUST_LOG".into(), "debug".into())]);
        assert_eq!(prog("cd /tmp/x && git log").as_deref(), Some("git log"));
        assert_eq!(prog("cd 'a b' && cd c && ls -la").as_deref(), Some("ls -la"));
    }

    #[test]
    fn rejects_anything_complex() {
        for c in [
            "git status | head",
            "git log > out.txt",
            "make; make test",
            "npm test &",
            "echo $(date)",
            "echo `date`",
            "(cd x && ls)",
            "sudo ls",
            "git status\nls",
            "echo 'unterminated",
            "mkdir x && ls",
            "distill show abc",
            "ls # comment",
            "",
        ] {
            assert!(analyze(c).is_none(), "should reject: {c:?}");
        }
    }

    #[test]
    fn quoting_round_trip() {
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote("plain"), "'plain'");
    }
}

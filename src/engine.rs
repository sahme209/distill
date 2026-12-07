//! The distillation pipeline.
//!
//! normalize -> processor -> replace -> drop -> collapse -> dedupe ->
//! squeeze blanks -> trim long lines -> budget (head + tail + protected)
//!
//! Every output line remembers which raw line it came from, so omitted
//! spans can point at exact line ranges in the stored full output.

use crate::config::Config;
use crate::filters::{CollapseRule, ElideRule, FilterSpec};
use anyhow::{Context, Result};
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// Patterns that mark a line as important: errors, warnings, failures,
/// stack frames, compiler pointers. Such lines survive drop rules and
/// line budgets.
const PROTECT: &str = r"(?ix)
    \b(error|errors|fatal|panic|panicked|exception|traceback|failed|failure|fail|failing
      |warning|warn|denied|refused|aborted|timeout|timed\ out|segmentation\ fault|undefined
      |unresolved|conflict|assert\w*)\b
    | error\[ | ^\s*E\s{2,} | ^\s+at\s.+[(:]\d+ | ^\s*-->\s | ^\s*\^+\s*$ | not\ found | cannot\s | can't\s | unable\ to
";

fn protect_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(PROTECT).expect("valid protect regex"))
}

fn ansi_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b[()][A-Za-z0-9]|\x1b[=>]")
            .expect("valid ansi regex")
    })
}

/// One line of distilled output.
#[derive(Debug, Clone)]
pub struct Line {
    pub text: String,
    /// 1-based line number in the raw output this line came from.
    pub no: usize,
    pub protected: bool,
    /// Set on omission markers: (first omitted raw line, last, count).
    pub gap: Option<(usize, usize, usize)>,
}

impl Line {
    fn new(text: String, no: usize, protected: bool) -> Line {
        Line { text, no, protected, gap: None }
    }
}

/// A filter spec with its regexes compiled.
pub struct Compiled<'a> {
    spec: &'a FilterSpec,
    replace: Vec<(Regex, &'a str)>,
    drop: Vec<Regex>,
    collapse: Vec<(Regex, &'a CollapseRule)>,
    elide: Vec<(Regex, &'a ElideRule)>,
    success_keep: Vec<Regex>,
    keep: Vec<Regex>,
    unprotect: Vec<Regex>,
    anchor: Vec<Regex>,
}

fn re(p: &str) -> Result<Regex> {
    Regex::new(p).with_context(|| format!("bad regex {p:?}"))
}

impl<'a> Compiled<'a> {
    pub fn new(spec: &'a FilterSpec) -> Result<Compiled<'a>> {
        if let Some(p) = &spec.processor {
            anyhow::ensure!(
                ["grep_group", "path_group", "git_status", "git_log"].contains(&p.as_str()),
                "unknown processor {p:?} (known: grep_group, path_group, git_status, git_log)"
            );
        }
        if let Some(m) = &spec.on_failure {
            anyhow::ensure!(m == "filter" || m == "keep_all", "on_failure must be \"filter\" or \"keep_all\"");
        }
        for c in &spec.collapse {
            if let Some(s) = &c.scope {
                anyhow::ensure!(s == "run" || s == "all", "collapse scope must be \"run\" or \"all\"");
            }
        }
        Ok(Compiled {
            spec,
            replace: spec.replace.iter().map(|r| Ok((re(&r.pattern)?, r.with.as_str()))).collect::<Result<_>>()?,
            drop: spec.drop.iter().map(|p| re(p)).collect::<Result<_>>()?,
            collapse: spec.collapse.iter().map(|c| Ok((re(&c.pattern)?, c))).collect::<Result<_>>()?,
            elide: spec.elide.iter().map(|e| Ok((re(&e.pattern)?, e))).collect::<Result<_>>()?,
            success_keep: spec.success_keep.iter().map(|p| re(p)).collect::<Result<_>>()?,
            keep: spec.keep.iter().map(|p| re(p)).collect::<Result<_>>()?,
            unprotect: spec.unprotect.iter().map(|p| re(p)).collect::<Result<_>>()?,
            anchor: spec.anchor.iter().map(|p| re(p)).collect::<Result<_>>()?,
        })
    }

    fn is_protected(&self, text: &str) -> bool {
        if self.keep.iter().any(|r| r.is_match(text)) {
            return true;
        }
        self.spec.protect_errors
            && protect_re().is_match(text)
            && !self.unprotect.iter().any(|r| r.is_match(text))
    }

    /// Raw lines this filter treats as protected (for `distill bench`).
    /// Lines folded on purpose by a `force` collapse rule are left out: they
    /// are summarised, not lost.
    pub fn protected_lines(&self, raw: &str) -> Vec<String> {
        normalize(raw)
            .into_iter()
            .filter(|l| self.is_protected(l))
            .filter(|l| !self.collapse.iter().any(|(r, c)| c.force && r.is_match(l)))
            .collect()
    }

    /// Run the full pipeline over raw command output.
    pub fn apply(&self, cfg: &Config, raw: &str, exit_code: i32) -> Vec<Line> {
        let failed = exit_code != 0;
        let keep_all = failed && self.spec.on_failure.as_deref() == Some("keep_all");

        let mut lines: Vec<Line> = normalize(raw)
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                let p = self.is_protected(&t);
                Line::new(t, i + 1, p)
            })
            .collect();

        match self.spec.processor.as_deref() {
            Some("grep_group") => lines = grep_group(lines, self.spec.group_limit.unwrap_or(8)),
            Some("path_group") => lines = path_group(lines),
            Some("git_status") => lines = git_status(lines),
            Some("git_log") => lines = git_log(lines),
            _ => {}
        }
        if let Some(n) = self.spec.diff_context {
            lines = diff_context(lines, n);
        }

        for line in &mut lines {
            for (r, with) in &self.replace {
                if r.is_match(&line.text) {
                    line.text = r.replace_all(&line.text, *with).into_owned();
                }
            }
        }

        if !self.anchor.is_empty() {
            for line in &mut lines {
                if line.gap.is_none() && self.anchor.iter().any(|r| r.is_match(&line.text)) {
                    line.protected = true;
                }
            }
        }

        if !keep_all {
            lines.retain(|l| l.protected || !self.drop.iter().any(|r| r.is_match(&l.text)));
            if self.spec.drop_warning_frames {
                lines = drop_warning_frames(lines);
            }
            for (r, rule) in &self.collapse {
                lines = collapse(lines, r, rule);
            }
            for (r, rule) in &self.elide {
                lines = elide(lines, r, rule);
            }
            if !failed && !self.success_keep.is_empty() && lines.iter().any(|l| self.success_keep.iter().any(|r| r.is_match(&l.text))) {
                lines = success_only(lines, &self.success_keep);
            }
        }

        if self.spec.fold_repeats {
            lines = fold_repeats(lines);
        }
        if self.spec.dedupe {
            lines = dedupe(lines);
        }
        lines = squeeze_blank(lines);

        let max_len = self.spec.max_line_len.unwrap_or(400);
        for l in &mut lines {
            let budget = if l.protected { max_len * 2 } else { max_len };
            truncate(&mut l.text, budget);
        }

        let max = self.spec.max_lines.unwrap_or(cfg.max_lines).max(4);
        let head = self.spec.head.unwrap_or(max / 2).min(max);
        let tail = self.spec.tail.unwrap_or(max / 4).min(max - head);
        budget(lines, max, head, tail)
    }
}

/// Strip ANSI escapes, resolve carriage-return progress bars, drop the
/// trailing newline.
pub fn normalize(raw: &str) -> Vec<String> {
    let body = raw.strip_suffix('\n').unwrap_or(raw);
    if body.is_empty() {
        return Vec::new();
    }
    body.split('\n')
        .map(|l| {
            let l = l.strip_suffix('\r').unwrap_or(l);
            let l = l.rsplit('\r').next().unwrap_or(l);
            let clean = ansi_re().replace_all(l, "");
            clean.trim_end().to_string()
        })
        .collect()
}

/// Render distilled lines. `id` is the stored-output id used in omission
/// hints; `None` when storage is off.
pub fn render(lines: &[Line], id: Option<&str>) -> String {
    let mut out = String::new();
    for l in lines {
        match (l.gap, id) {
            (Some((0, _, n)), Some(id)) => out.push_str(&format!("… {} omitted (distill show {id})", plural(n))),
            (Some((a, b, n)), Some(id)) => {
                out.push_str(&format!("… {} omitted (distill show {id} --lines {a}-{b})", plural(n)))
            }
            (Some((_, _, n)), None) => out.push_str(&format!("… {} omitted", plural(n))),
            (None, _) => out.push_str(&l.text),
        }
        out.push('\n');
    }
    out
}

fn plural(n: usize) -> String {
    if n == 1 { "1 line".into() } else { format!("{n} lines") }
}

/// Group `path:line:text` rows: each run of two or more rows from the same
/// file gets one header and is capped at `limit` rows; a lone row stays as
/// `path:line: text`. Lines that are not such rows
/// stay exactly where they were, so tools that print their own headers or
/// summaries keep their order.
fn grep_group(lines: Vec<Line>, limit: usize) -> Vec<Line> {
    static WITH_NO: OnceLock<Regex> = OnceLock::new();
    static NO_NO: OnceLock<Regex> = OnceLock::new();
    let with_no = WITH_NO.get_or_init(|| Regex::new(r"^([^:\s][^:]*):(\d+):(.*)$").unwrap());
    let no_no = NO_NO.get_or_init(|| Regex::new(r"^([^:\s][^:]*[./][^:]*):(.*)$").unwrap());

    let mut out = Vec::new();
    let mut run: Vec<Line> = Vec::new();
    let mut run_file = String::new();
    let mut heads: Vec<(usize, usize)> = Vec::new();
    let flush = |file: &str, run: &mut Vec<Line>, out: &mut Vec<Line>, heads: &mut Vec<(usize, usize)>| {
        if run.is_empty() {
            return;
        }
        let n = run.len();
        heads.push((out.len(), file.len()));
        if n == 1 {
            // A lone match stays one grep-style line: `path:12: text`.
            let l = run.pop().unwrap();
            out.push(Line::new(format!("{file}:{}", l.text.trim_start()), l.no, l.protected));
            return;
        }
        out.push(Line::new(format!("{file} ({n})"), run[0].no, false));
        if n > limit {
            let rest: Vec<Line> = run.split_off(limit);
            out.append(run);
            out.push(gap_line(rest[0].no, rest[rest.len() - 1].no, rest.len()));
        } else {
            out.append(run);
        }
    };
    for l in lines {
        let parsed = with_no
            .captures(&l.text)
            .map(|c| (c[1].to_string(), format!("{}: {}", &c[2], c[3].trim())))
            .or_else(|| no_no.captures(&l.text).map(|c| (c[1].to_string(), c[2].trim().to_string())));
        match parsed {
            Some((file, rest)) => {
                if file != run_file {
                    flush(&run_file, &mut run, &mut out, &mut heads);
                    run_file = file;
                }
                run.push(Line::new(format!("  {rest}"), l.no, l.protected));
            }
            None => {
                flush(&run_file, &mut run, &mut out, &mut heads);
                run_file.clear();
                out.push(l);
            }
        }
    }
    flush(&run_file, &mut run, &mut out, &mut heads);
    strip_shared_root(out, &heads)
}

/// When every file header shares a long directory prefix (a search under
/// `~/.cargo/registry/src/...`), print it once as `root/` and show the
/// headers relative to it.
fn strip_shared_root(mut out: Vec<Line>, heads: &[(usize, usize)]) -> Vec<Line> {
    if heads.len() < 2 {
        return out;
    }
    let file = |&(i, len): &(usize, usize)| out[i].text[..len].to_string();
    let files: Vec<String> = heads.iter().map(file).collect();
    let mut prefix: &str = files[0].rsplit_once('/').map_or("", |(d, _)| d);
    for f in &files[1..] {
        while !prefix.is_empty() && !(f.starts_with(prefix) && f[prefix.len()..].starts_with('/')) {
            prefix = prefix.rsplit_once('/').map_or("", |(d, _)| d);
        }
    }
    if prefix.len() < 12 {
        return out;
    }
    let cut = prefix.len() + 1;
    let root = Line::new(format!("{prefix}/"), out[heads[0].0].no, true);
    for &(i, _) in heads {
        out[i].text.replace_range(..cut, "");
    }
    out.insert(heads[0].0, root);
    out
}

/// Group file paths by directory: the shared root is printed once, then
/// one line per directory listing its entries.
fn path_group(lines: Vec<Line>) -> Vec<Line> {
    let is_path = |t: &str| !t.is_empty() && !t.contains(": ") && !t.contains('\t') && t.contains('/');
    let paths: Vec<&Line> = lines.iter().filter(|l| !l.protected && is_path(&l.text)).collect();
    if paths.len() < 4 {
        return lines;
    }
    // Longest common directory prefix.
    let mut prefix: &str = paths[0].text.rsplit_once('/').map_or("", |(d, _)| d);
    for p in &paths[1..] {
        while !(p.text.starts_with(prefix) && p.text[prefix.len()..].starts_with('/')) && !prefix.is_empty() {
            prefix = prefix.rsplit_once('/').map_or("", |(d, _)| d);
        }
    }
    let strip = if prefix.len() > 1 { prefix.len() + 1 } else { 0 };
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, (usize, Vec<String>)> = Default::default();
    let mut out = Vec::new();
    if strip > 0 {
        out.push(Line::new(format!("{prefix}/"), paths[0].no, false));
    }
    for l in lines {
        if l.protected || !is_path(&l.text) {
            out.push(l);
            continue;
        }
        let rel = &l.text[strip.min(l.text.len())..];
        let (dir, name) = rel.rsplit_once('/').map_or((".", rel), |(d, n)| (d, n));
        let e = groups.entry(dir.to_string()).or_insert_with(|| {
            order.push(dir.to_string());
            (l.no, Vec::new())
        });
        e.1.push(if name.is_empty() { ".".into() } else { name.to_string() });
    }
    for dir in order {
        let (no, names) = groups.remove(&dir).unwrap_or_default();
        // `a.rs b.rs c.rs` -> `(3 × .rs): a b c` when every name shares it.
        let ext = names[0].rsplit_once('.').map(|(_, e)| e).filter(|e| !e.is_empty() && e.len() <= 6);
        let shared = names.len() >= 3
            && ext.is_some_and(|e| names.iter().all(|n| n.rsplit_once('.').is_some_and(|(b, x)| x == e && !b.is_empty())));
        let text = match ext.filter(|_| shared) {
            Some(e) => {
                let stems: Vec<&str> = names.iter().map(|n| &n[..n.len() - e.len() - 1]).collect();
                format!("  {dir}/ ({} × .{e}): {}", names.len(), stems.join(" "))
            }
            None => format!("  {dir}/ ({}): {}", names.len(), names.join(" ")),
        };
        out.push(Line::new(text, no, false));
    }
    out
}

/// Long-form `git status` to porcelain-style short lines:
/// `## main...origin/main [ahead 2]`, `A  staged.rs`, ` M changed.rs`,
/// `?? new/`. Anything it doesn't recognise is kept as is.
fn git_status(lines: Vec<Line>) -> Vec<Line> {
    static ENTRY: OnceLock<Regex> = OnceLock::new();
    let entry = ENTRY.get_or_init(|| {
        Regex::new(r"^\t(?:(new file|modified|deleted|renamed|copied|typechange|both modified|both added|both deleted|added by us|added by them|deleted by us|deleted by them):\s+)?(.+)$").unwrap()
    });
    #[derive(PartialEq)]
    enum Sec {
        None,
        Staged,
        Unstaged,
        Untracked,
        Unmerged,
        Ignored,
    }
    let mut sec = Sec::None;
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    let mut branch: Option<usize> = None;
    for l in lines {
        let t = l.text.as_str();
        if let Some(b) = t.strip_prefix("On branch ") {
            branch = Some(out.len());
            out.push(Line::new(format!("## {b}"), l.no, l.protected));
            continue;
        }
        if let Some(i) = branch {
            let up = |s: &str| s.trim_end_matches('.').trim_matches('\'').to_string();
            let tail = if let Some(r) = t.strip_prefix("Your branch is up to date with ") {
                Some(format!("...{}", up(r)))
            } else if let Some(r) = t.strip_prefix("Your branch is ahead of ") {
                r.split_once(" by ").map(|(u, n)| format!("...{} [ahead {}]", up(u), n.split_whitespace().next().unwrap_or("?")))
            } else if let Some(r) = t.strip_prefix("Your branch is behind ") {
                r.split_once(" by ").map(|(u, n)| format!("...{} [behind {}]", up(u), n.split_whitespace().next().unwrap_or("?")))
            } else {
                None
            };
            if let Some(tail) = tail {
                out[i].text.push_str(&tail);
                continue;
            }
        }
        match t {
            "Changes to be committed:" => {
                sec = Sec::Staged;
                continue;
            }
            "Changes not staged for commit:" => {
                sec = Sec::Unstaged;
                continue;
            }
            "Untracked files:" => {
                sec = Sec::Untracked;
                continue;
            }
            "Unmerged paths:" => {
                sec = Sec::Unmerged;
                continue;
            }
            "Ignored files:" => {
                sec = Sec::Ignored;
                continue;
            }
            _ => {}
        }
        if let (Some(c), false) = (entry.captures(t), sec == Sec::None) {
            let kind = c.get(1).map_or("", |m| m.as_str());
            let path = &c[2];
            let code = match kind {
                "new file" => 'A',
                "modified" => 'M',
                "deleted" => 'D',
                "renamed" => 'R',
                "copied" => 'C',
                "typechange" => 'T',
                _ => 'U',
            };
            let text = match sec {
                Sec::Staged => format!("{code}  {path}"),
                Sec::Unstaged => format!(" {code} {path}"),
                Sec::Untracked => format!("?? {path}"),
                Sec::Ignored => format!("!! {path}"),
                Sec::Unmerged => format!("UU {path} ({kind})"),
                Sec::None => unreachable!(),
            };
            out.push(Line::new(text, l.no, l.protected || sec == Sec::Unmerged));
            continue;
        }
        out.push(l);
    }
    out
}

/// After a warning (not an error), drop the code frame that follows it
/// (`  3 | code`, `    |  ^~~~`). Error frames are kept.
fn drop_warning_frames(lines: Vec<Line>) -> Vec<Line> {
    static FRAME: OnceLock<Regex> = OnceLock::new();
    static WARN: OnceLock<Regex> = OnceLock::new();
    static ERR: OnceLock<Regex> = OnceLock::new();
    let frame = FRAME.get_or_init(|| Regex::new(r"^\s*(?:\d+\s*)?\|(?:\s|$)|^\s*[\^~]+\s*$|^\s*=\s+(?:note|help):").unwrap());
    let warn = WARN.get_or_init(|| Regex::new(r"(?i)\bwarning\b").unwrap());
    let err = ERR.get_or_init(|| Regex::new(r"(?i)\berror\b").unwrap());
    let mut out = Vec::with_capacity(lines.len());
    let mut in_warning = false;
    for l in lines {
        if frame.is_match(&l.text) && l.gap.is_none() {
            if in_warning && !err.is_match(&l.text) {
                continue;
            }
        } else {
            in_warning = warn.is_match(&l.text) && !err.is_match(&l.text);
        }
        out.push(l);
    }
    out
}

fn fill(rule: &CollapseRule, r: &Regex, group: &[Line]) -> String {
    let first = &group[0].text;
    let last = &group[group.len() - 1].text;
    let cap1 = r
        .captures(first)
        .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
        .unwrap_or_default();
    rule.summary
        .replace("{count}", &group.len().to_string())
        .replace("{first}", first.trim())
        .replace("{last}", last.trim())
        .replace("{1}", &cap1)
}

fn collapse(lines: Vec<Line>, r: &Regex, rule: &CollapseRule) -> Vec<Line> {
    let min = rule.min.unwrap_or(2).max(1);
    let hit = |l: &Line| l.gap.is_none() && (!l.protected || rule.force) && r.is_match(&l.text);

    if rule.scope.as_deref() == Some("all") {
        let idx: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| hit(l)).map(|(i, _)| i).collect();
        if idx.len() < min {
            return lines;
        }
        let group: Vec<Line> = idx.iter().map(|&i| lines[i].clone()).collect();
        let summary = Line::new(fill(rule, r, &group), group[0].no, group.iter().any(|l| l.protected));
        let first = idx[0];
        let skip: BTreeSet<usize> = idx.into_iter().collect();
        let mut out = Vec::with_capacity(lines.len());
        for (i, l) in lines.into_iter().enumerate() {
            if i == first {
                out.push(summary.clone());
            } else if !skip.contains(&i) {
                out.push(l);
            }
        }
        return out;
    }

    let mut out = Vec::with_capacity(lines.len());
    let mut run: Vec<Line> = Vec::new();
    let flush = |run: &mut Vec<Line>, out: &mut Vec<Line>| {
        if run.len() >= min {
            let protected = run.iter().any(|l| l.protected);
            out.push(Line::new(fill(rule, r, run), run[0].no, protected));
            run.clear();
        } else {
            out.append(run);
        }
    };
    for l in lines {
        if hit(&l) {
            run.push(l);
        } else {
            flush(&mut run, &mut out);
            out.push(l);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// One-line commit headers for `git log` and `git show`, like `--oneline`
/// plus author and date: `b8443ca59 (HEAD -> main) Fix the parser (Ann Lee,
/// 2 Dec 2026)`. The message body follows, indented. The `Merge:` parents
/// line goes; author e-mail addresses are never printed.
fn git_log(lines: Vec<Line>) -> Vec<Line> {
    static RE: OnceLock<[Regex; 3]> = OnceLock::new();
    let [commit, author, date] = RE.get_or_init(|| {
        [
            Regex::new(r"^commit ([0-9a-f]{40})(.*)$").unwrap(),
            Regex::new(r"^Author:\s+(.*?)\s*(?:<[^>]*>)?$").unwrap(),
            Regex::new(r"^Date:\s+(?:\w{3} (\w{3}) (\d+) [\d:]+ (\d{4}) [+-]\d{4}|(.*))$").unwrap(),
        ]
    });
    let mut out = Vec::with_capacity(lines.len());
    let mut it = lines.into_iter().peekable();
    while let Some(mut l) = it.next() {
        let Some(c) = commit.captures(&l.text) else {
            out.push(l);
            continue;
        };
        let mut head = format!("{}{}", &c[1][..9], &c[2]);
        let (mut who, mut when) = (None, None);
        while let Some(next) = it.peek() {
            let t = &next.text;
            if t.starts_with("Merge: ") {
            } else if let Some(a) = author.captures(t).filter(|_| who.is_none()) {
                who = Some(a[1].to_string());
            } else if let Some(d) = date.captures(t).filter(|_| when.is_none()) {
                when = Some(match d.get(4) {
                    Some(raw) => raw.as_str().to_string(),
                    None => format!("{} {} {}", &d[2], &d[1], &d[3]),
                });
            } else {
                break;
            }
            l.protected |= next.protected;
            it.next();
        }
        // The subject (first message line) joins the header.
        while it.peek().is_some_and(|n| n.text.is_empty()) {
            it.next();
        }
        if let Some(subject) = it.next_if(|n| n.text.starts_with("    ") && !n.text.trim().is_empty()) {
            head.push(' ');
            head.push_str(subject.text.trim());
            l.protected |= subject.protected;
        }
        match (who, when) {
            (Some(w), Some(d)) => head.push_str(&format!(" ({w}, {d})")),
            (Some(x), None) | (None, Some(x)) => head.push_str(&format!(" ({x})")),
            (None, None) => {}
        }
        l.text = head;
        out.push(l);
    }
    out
}

/// Unified-diff hunks with at most `n` unchanged lines around each change,
/// split where a longer unchanged run sits between two changes. The `@@`
/// headers are rewritten so line numbers stay exact: the result is what
/// `git diff -U<n>` prints. Anything that doesn't parse is left as is.
fn diff_context(lines: Vec<Line>, n: usize) -> Vec<Line> {
    static HUNK: OnceLock<Regex> = OnceLock::new();
    let hunk = HUNK.get_or_init(|| Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$").unwrap());
    let num = |m: Option<regex::Match>| m.map_or(1, |m| m.as_str().parse::<usize>().unwrap_or(0));
    let mut out = Vec::with_capacity(lines.len());
    let mut lines = lines.into_iter().peekable();
    while let Some(l) = lines.next() {
        let Some(c) = hunk.captures(&l.text) else {
            out.push(l);
            continue;
        };
        let (old0, mut old_left) = (num(c.get(1)), num(c.get(2)));
        let (new0, mut new_left) = (num(c.get(3)), num(c.get(4)));
        let suffix = c[5].to_string();
        // Body: (line, kind, old line no, new line no).
        let mut body: Vec<(Line, u8, usize, usize)> = Vec::new();
        let (mut o, mut w) = (old0, new0);
        let mut ok = true;
        while old_left > 0 || new_left > 0 {
            let Some(next) = lines.peek() else { ok = false; break };
            let kind = next.text.bytes().next().unwrap_or(b' ');
            match kind {
                b' ' if old_left > 0 && new_left > 0 => {
                    body.push((lines.next().unwrap(), b' ', o, w));
                    (o, w, old_left, new_left) = (o + 1, w + 1, old_left - 1, new_left - 1);
                }
                b'-' if old_left > 0 => {
                    body.push((lines.next().unwrap(), b'-', o, w));
                    (o, old_left) = (o + 1, old_left - 1);
                }
                b'+' if new_left > 0 => {
                    body.push((lines.next().unwrap(), b'+', o, w));
                    (w, new_left) = (w + 1, new_left - 1);
                }
                b'\\' => body.push((lines.next().unwrap(), b'\\', o, w)),
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if lines.peek().is_some_and(|l| l.text.starts_with('\\')) {
            let l = lines.next().unwrap();
            body.push((l, b'\\', o, w));
        }
        // Keep changes, their `\ No newline` notes, and `n` lines around them.
        let changed: Vec<usize> = (0..body.len()).filter(|&i| body[i].1 != b' ').collect();
        let mut keep: Vec<bool> = body.iter().map(|b| b.0.protected).collect();
        for &i in &changed {
            let hi = (i + n).min(body.len() - 1);
            keep[i.saturating_sub(n)..=hi].iter_mut().for_each(|k| *k = true);
        }
        if !ok || changed.is_empty() || keep.iter().all(|k| *k) {
            out.push(l);
            out.extend(body.into_iter().map(|b| b.0));
            continue;
        }
        let mut first = true;
        let mut i = 0;
        while i < body.len() {
            if !keep[i] {
                i += 1;
                continue;
            }
            let start = i;
            while i < body.len() && keep[i] {
                i += 1;
            }
            let seg = &body[start..i];
            let oc = seg.iter().filter(|b| b.1 == b' ' || b.1 == b'-').count();
            let nc = seg.iter().filter(|b| b.1 == b' ' || b.1 == b'+').count();
            let range = |s: usize, c: usize| match c {
                0 => format!("{},0", s.saturating_sub(1)),
                1 => s.to_string(),
                _ => format!("{s},{c}"),
            };
            let text = format!(
                "@@ -{} +{} @@{}",
                range(seg[0].2, oc),
                range(seg[0].3, nc),
                if first { suffix.as_str() } else { "" }
            );
            let no = if first { l.no } else { seg[0].0.no };
            out.push(Line::new(text, no, l.protected));
            first = false;
            for b in &body[start..i] {
                out.push(b.0.clone());
            }
        }
    }
    out
}

fn gap_line(first: usize, last: usize, count: usize) -> Line {
    Line { text: String::new(), no: first, protected: false, gap: Some((first, last.max(first), count)) }
}

/// Runs of `min`+ matching lines keep `keep` lines, then an exact pointer.
fn elide(lines: Vec<Line>, r: &Regex, rule: &ElideRule) -> Vec<Line> {
    let min = rule.min.unwrap_or(10).max(2);
    let keep = rule.keep.unwrap_or(3).min(min - 1);
    let hit = |l: &Line| l.gap.is_none() && !l.protected && r.is_match(&l.text);
    let mut out = Vec::with_capacity(lines.len());
    let mut run: Vec<Line> = Vec::new();
    let flush = |run: &mut Vec<Line>, out: &mut Vec<Line>| {
        if run.len() >= min {
            let rest = run.split_off(keep);
            out.append(run);
            out.push(gap_line(rest[0].no, rest[rest.len() - 1].no, rest.len()));
            run.clear();
        } else {
            out.append(run);
        }
    };
    for l in lines {
        if hit(&l) {
            run.push(l);
        } else {
            flush(&mut run, &mut out);
            out.push(l);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Successful run: keep summary lines and protected lines; everything else
/// is announced by a single pointer to the full output.
fn success_only(lines: Vec<Line>, keep: &[Regex]) -> Vec<Line> {
    lines
        .into_iter()
        .filter(|l| l.gap.is_none() && (l.protected || keep.iter().any(|r| r.is_match(&l.text))))
        .collect()
    // No marker: the footer already points at the full output, and the
    // dropped lines are by definition not errors.
}

/// Keep the first copy of each non-trivial line that repeats anywhere in
/// the output, annotated with the total count; drop the later copies.
fn fold_repeats(lines: Vec<Line>) -> Vec<Line> {
    use std::collections::HashMap;
    let key = |l: &Line| -> Option<String> {
        let t = l.text.trim();
        (l.gap.is_none() && t.chars().filter(|c| c.is_alphanumeric()).count() >= 8).then(|| t.to_string())
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for l in &lines {
        if let Some(k) = key(l) {
            *counts.entry(k).or_default() += 1;
        }
    }
    let mut seen: std::collections::HashSet<String> = Default::default();
    let mut out = Vec::with_capacity(lines.len());
    for mut l in lines {
        if let Some(k) = key(&l) {
            let n = counts[&k];
            if n > 1 {
                if !seen.insert(k) {
                    continue;
                }
                l.text = format!("{}  (x{n} in total)", l.text);
            }
        }
        out.push(l);
    }
    out
}

fn dedupe(lines: Vec<Line>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    let mut count = 1usize;
    for l in lines {
        if let Some(prev) = out.last() {
            if prev.gap.is_none() && l.gap.is_none() && !l.text.trim().is_empty() && prev.text == l.text {
                count += 1;
                continue;
            }
        }
        if count > 1 {
            if let Some(prev) = out.last_mut() {
                prev.text = format!("{}  (x{count})", prev.text);
            }
        }
        count = 1;
        out.push(l);
    }
    if count > 1 {
        if let Some(prev) = out.last_mut() {
            prev.text = format!("{}  (x{count})", prev.text);
        }
    }
    out
}

fn squeeze_blank(lines: Vec<Line>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    for l in lines {
        let blank = l.gap.is_none() && l.text.trim().is_empty();
        if blank && out.last().is_none_or(|p| p.gap.is_none() && p.text.trim().is_empty()) {
            continue;
        }
        out.push(l);
    }
    while out.last().is_some_and(|l| l.gap.is_none() && l.text.trim().is_empty()) {
        out.pop();
    }
    out
}

fn truncate(text: &mut String, max: usize) {
    let n = text.chars().count();
    if n > max {
        let cut: String = text.chars().take(max).collect();
        *text = format!("{cut} …[+{} chars]", n - max);
    }
}

/// Keep `head` lines, `tail` lines, and every protected line (with one line
/// of context either side) up to a hard cap; mark the gaps.
fn budget(lines: Vec<Line>, max: usize, head: usize, tail: usize) -> Vec<Line> {
    let n = lines.len();
    if n <= max {
        return lines;
    }
    let mut keep = vec![false; n];
    for k in keep.iter_mut().take(head) {
        *k = true;
    }
    for k in keep.iter_mut().skip(n.saturating_sub(tail)) {
        *k = true;
    }
    // Error-safe: protected lines survive, with context, up to 3x the budget.
    let hard_cap = max * 3;
    let mut kept = keep.iter().filter(|k| **k).count();
    for (i, line) in lines.iter().enumerate() {
        if kept >= hard_cap {
            break;
        }
        if line.protected {
            for k in &mut keep[i.saturating_sub(1)..=(i + 1).min(n - 1)] {
                if !*k {
                    *k = true;
                    kept += 1;
                }
            }
        }
    }
    let mut out = Vec::with_capacity(kept + 8);
    let mut i = 0;
    let mut lines = lines.into_iter().map(Some).collect::<Vec<_>>();
    while i < n {
        if keep[i] {
            out.push(lines[i].take().unwrap());
            i += 1;
            continue;
        }
        let start = i;
        while i < n && !keep[i] {
            i += 1;
        }
        let first = lines[start].as_ref().unwrap().no;
        let last = lines[i - 1].as_ref().unwrap().no;
        let count = i - start;
        out.push(Line { text: String::new(), no: first, protected: false, gap: Some((first, last.max(first), count)) });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filters::{FilterFile, FilterSpec};

    fn spec(toml_text: &str) -> FilterSpec {
        let f: FilterFile = toml::from_str(toml_text).unwrap();
        f.filter.into_iter().next().unwrap()
    }

    fn run(s: &FilterSpec, raw: &str, code: i32) -> String {
        render(&Compiled::new(s).unwrap().apply(&Config::default(), raw, code), Some("abc123"))
    }

    #[test]
    fn strips_ansi_and_progress() {
        let n = normalize("\x1b[32mok\x1b[0m\r\n10%\r50%\r100%\n");
        assert_eq!(n, vec!["ok", "100%"]);
    }

    #[test]
    fn drop_never_removes_errors() {
        let s = spec(r#"[[filter]]
name = "t"
commands = ["t"]
drop = ['.*']"#);
        let out = run(&s, "noise\nerror: boom\nmore noise\n", 1);
        assert_eq!(out, "error: boom\n");
    }

    #[test]
    fn collapse_runs_and_all() {
        let s = spec(r#"[[filter]]
name = "t"
commands = ["t"]
collapse = [
  { pattern = '^\s+Compiling (\S+)', summary = "Compiling {count} crates" },
  { pattern = 'deprecated', summary = "{count} deprecation warnings", scope = "all", force = true },
]"#);
        let raw = "  Compiling a v1\n  Compiling b v1\n  Compiling c v1\nwarn deprecated x\nmid\nwarn deprecated y\n";
        assert_eq!(run(&s, raw, 0), "Compiling 3 crates\n2 deprecation warnings\nmid\n");
    }

    #[test]
    fn budget_keeps_errors_from_the_middle() {
        let s = spec(r#"[[filter]]
name = "t"
commands = ["t"]
max_lines = 10
head = 3
tail = 2"#);
        let mut raw = String::new();
        for i in 1..=100 {
            if i == 50 {
                raw.push_str("thread 'main' panicked at src/x.rs:3\n");
            } else {
                raw.push_str(&format!("line {i}\n"));
            }
        }
        let out = run(&s, &raw, 101);
        assert!(out.contains("panicked"), "{out}");
        assert!(out.contains("line 49") && out.contains("line 51"), "context kept: {out}");
        assert!(out.contains("--lines 4-48"), "{out}");
        assert!(out.starts_with("line 1\nline 2\nline 3\n"));
        assert!(out.ends_with("line 99\nline 100\n"));
    }

    #[test]
    fn anchor_lines_survive_the_budget_after_replace() {
        let s = spec(r#"[[filter]]
name = "t"
commands = ["t"]
protect_errors = false
replace = [{ pattern = '^commit ([0-9a-f]{4})[0-9a-f]+$', with = "commit $1" }]
anchor = ['^commit [0-9a-f]{4}$']
max_lines = 10
head = 3
tail = 2"#);
        let mut raw = String::new();
        for c in 0..8 {
            raw.push_str(&format!("commit {c:x}abc{c:x}ffff\n"));
            for b in 0..5 {
                raw.push_str(&format!("  body {c} {b}\n"));
            }
        }
        let out = run(&s, &raw, 0);
        for c in 0..8 {
            assert!(out.contains(&format!("commit {c:x}abc\n")), "commit {c} missing:\n{out}");
        }
    }

    #[test]
    fn dedupe_counts() {
        let s = spec("[[filter]]\nname = \"t\"\ncommands = [\"t\"]");
        assert_eq!(run(&s, "a\na\na\nb\n", 0), "a  (x3)\nb\n");
    }

    #[test]
    fn grep_group_groups_by_file() {
        let s = spec(r#"[[filter]]
name = "g"
commands = ["rg"]
processor = "grep_group"
group_limit = 2
protect_errors = false"#);
        let raw = "src/a.rs:1:fn a()\nsrc/a.rs:5:fn b()\nsrc/a.rs:9:fn c()\nsrc/b.rs:2:fn d()\n";
        let out = run(&s, raw, 0);
        assert_eq!(
            out,
            "src/a.rs (3)\n  1: fn a()\n  5: fn b()\n… 1 line omitted (distill show abc123 --lines 3-3)\nsrc/b.rs:2: fn d()\n"
        );
    }

    #[test]
    fn keep_all_on_failure_skips_drops() {
        let s = spec(r#"[[filter]]
name = "t"
commands = ["t"]
drop = ['^noise']
on_failure = "keep_all""#);
        assert_eq!(run(&s, "noise\nok\n", 0), "ok\n");
        assert_eq!(run(&s, "noise\nok\n", 2), "noise\nok\n");
    }

    #[test]
    fn elide_keeps_head_of_long_runs_with_exact_pointer() {
        let s = spec(r#"[[filter]]
name = "t"
commands = []
protect_errors = false
elide = [{ pattern = '^-', min = 5, keep = 2 }]"#);
        let raw = "@@ -1,8 +0,0 @@\n-a\n-b\n-c\n-d\n-e\n-f\n+new\n";
        assert_eq!(run(&s, raw, 0), "@@ -1,8 +0,0 @@\n-a\n-b\n… 4 lines omitted (distill show abc123 --lines 4-7)\n+new\n");
    }

    #[test]
    fn success_keep_only_on_success_and_never_drops_errors() {
        let s = spec(r#"[[filter]]
name = "t"
commands = []
success_keep = ['^result:']"#);
        let raw = "step 1\nstep 2\nwarning: slow disk\nresult: ok\n";
        assert_eq!(run(&s, raw, 0), "warning: slow disk\nresult: ok\n");
        assert_eq!(run(&s, raw, 1), raw, "a failed run keeps everything");
    }

    #[test]
    fn fold_repeats_keeps_first_copy_and_every_unique_line() {
        let s = spec(r#"[[filter]]
name = "t"
commands = []
fold_repeats = true"#);
        let raw = "a.swift:1: error: bad call\n  note: did you mean plus\na.swift:2: error: bad call\n  note: did you mean plus\n";
        assert_eq!(
            run(&s, raw, 1),
            "a.swift:1: error: bad call\n  note: did you mean plus  (x2 in total)\na.swift:2: error: bad call\n"
        );
    }

    #[test]
    fn grep_group_keeps_unparsed_lines_in_place() {
        let s = spec(r#"[[filter]]
name = "t"
commands = []
processor = "grep_group"
protect_errors = false"#);
        // ESLint-style: a bare file header, then indented rows. Order must hold.
        let raw = "src/a.js\n  1:1  error  no-undef\nsrc/b.js\n  2:2  error  semi\n";
        assert_eq!(run(&s, raw, 1), raw);
    }

    #[test]
    fn grep_group_prints_a_long_shared_root_once() {
        let s = spec(r#"[[filter]]
name = "t"
commands = []
processor = "grep_group"
protect_errors = false"#);
        let raw = "/home/u/.cargo/registry/src/a/x.rs:1:fn a()\n/home/u/.cargo/registry/src/a/x.rs:2:fn b()\n/home/u/.cargo/registry/src/b/y.rs:3:fn c()\n";
        assert_eq!(
            run(&s, raw, 0),
            "/home/u/.cargo/registry/src/\na/x.rs (2)\n  1: fn a()\n  2: fn b()\nb/y.rs:3: fn c()\n"
        );
        // Short shared roots stay in the paths.
        let raw = "src/a.rs:1:x\nsrc/b.rs:2:y\n";
        assert_eq!(run(&s, raw, 0), "src/a.rs:1: x\nsrc/b.rs:2: y\n");
    }

    #[test]
    fn git_log_joins_commit_headers() {
        let s = spec(r#"[[filter]]
name = "t"
commands = []
processor = "git_log"
protect_errors = false
drop = ['^$']"#);
        let raw = "commit 3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f (HEAD -> main)\nMerge: 1111111 2222222\nAuthor: Ann Lee <ann@example.com>\nDate:   Mon Nov 24 10:11:12 2026 +0100\n\n    Fix the parser\n\n    Longer body.\n\ncommit 4a51093f7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nAuthor: Bo <bo@example.com>\nDate:   2026-11-22\n\n    Second\n";
        assert_eq!(
            run(&s, raw, 0),
            "3e85c6c14 (HEAD -> main) Fix the parser (Ann Lee, 24 Nov 2026)\n    Longer body.\n4a51093f7 Second (Bo, 2026-11-22)\n"
        );
    }

    #[test]
    fn diff_context_matches_git_u1() {
        let s = spec(r#"[[filter]]
name = "t"
commands = []
protect_errors = false
dedupe = false
diff_context = 1"#);
        // One hunk with two changes 4 unchanged lines apart: -U1 splits it.
        let raw = "@@ -1,10 +1,10 @@ fn main\n a\n b\n-c\n+C\n d\n e\n f\n g\n-h\n+H\n i\n j\n";
        assert_eq!(
            run(&s, raw, 0),
            "@@ -2,3 +2,3 @@ fn main\n b\n-c\n+C\n d\n@@ -7,3 +7,3 @@\n g\n-h\n+H\n i\n"
        );
        // Pure addition at the top of a file, and a hunk with nothing to trim.
        let raw = "@@ -1,3 +1,4 @@\n+new\n a\n b\n c\n@@ -9,2 +10,2 @@\n x\n-y\n+Y\n";
        assert_eq!(run(&s, raw, 0), "@@ -1 +1,2 @@\n+new\n a\n@@ -9,2 +10,2 @@\n x\n-y\n+Y\n");
    }
}

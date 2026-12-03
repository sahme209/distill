//! The distillation pipeline.
//!
//! normalize -> processor -> replace -> drop -> collapse -> dedupe ->
//! squeeze blanks -> trim long lines -> budget (head + tail + protected)
//!
//! Every output line remembers which raw line it came from, so omitted
//! spans can point at exact line ranges in the stored full output.

use crate::config::Config;
use crate::filters::{CollapseRule, FilterSpec};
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
    keep: Vec<Regex>,
    unprotect: Vec<Regex>,
}

fn re(p: &str) -> Result<Regex> {
    Regex::new(p).with_context(|| format!("bad regex {p:?}"))
}

impl<'a> Compiled<'a> {
    pub fn new(spec: &'a FilterSpec) -> Result<Compiled<'a>> {
        if let Some(p) = &spec.processor {
            anyhow::ensure!(
                p == "grep_group" || p == "path_group",
                "unknown processor {p:?} (known: grep_group, path_group)"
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
            keep: spec.keep.iter().map(|p| re(p)).collect::<Result<_>>()?,
            unprotect: spec.unprotect.iter().map(|p| re(p)).collect::<Result<_>>()?,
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
            _ => {}
        }

        for line in &mut lines {
            for (r, with) in &self.replace {
                if r.is_match(&line.text) {
                    line.text = r.replace_all(&line.text, *with).into_owned();
                }
            }
        }

        if !keep_all {
            lines.retain(|l| l.protected || !self.drop.iter().any(|r| r.is_match(&l.text)));
            for (r, rule) in &self.collapse {
                lines = collapse(lines, r, rule);
            }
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

fn grep_group(lines: Vec<Line>, limit: usize) -> Vec<Line> {
    static WITH_NO: OnceLock<Regex> = OnceLock::new();
    static NO_NO: OnceLock<Regex> = OnceLock::new();
    let with_no = WITH_NO.get_or_init(|| Regex::new(r"^([^:\s][^:]*):(\d+):(.*)$").unwrap());
    let no_no = NO_NO.get_or_init(|| Regex::new(r"^([^:\s][^:]*[./][^:]*):(.*)$").unwrap());

    // Preserve the order in which files first appear.
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Vec<Line>> = Default::default();
    let mut other: Vec<Line> = Vec::new();
    for l in lines {
        let parsed = with_no
            .captures(&l.text)
            .map(|c| (c[1].to_string(), format!("{}: {}", &c[2], c[3].trim())))
            .or_else(|| no_no.captures(&l.text).map(|c| (c[1].to_string(), c[2].trim().to_string())));
        match parsed {
            Some((file, rest)) => {
                if !groups.contains_key(&file) {
                    order.push(file.clone());
                }
                groups.entry(file).or_default().push(Line::new(format!("  {rest}"), l.no, l.protected));
            }
            None => other.push(l),
        }
    }
    if order.is_empty() {
        return other;
    }
    let mut out = Vec::new();
    for file in order {
        let mut g = groups.remove(&file).unwrap_or_default();
        let n = g.len();
        let first_no = g[0].no;
        out.push(Line::new(format!("{file} ({n})"), first_no, false));
        if n > limit {
            let rest: Vec<Line> = g.split_off(limit);
            out.extend(g);
            let (a, b) = (rest[0].no, rest[rest.len() - 1].no);
            out.push(Line { text: String::new(), no: a, protected: false, gap: Some((a, b, rest.len())) });
        } else {
            out.extend(g);
        }
    }
    out.extend(other);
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
        out.push(Line::new(format!("  {dir}/ ({}): {}", names.len(), names.join("  ")), no, false));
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
            "src/a.rs (3)\n  1: fn a()\n  5: fn b()\n… 1 line omitted (distill show abc123 --lines 3-3)\nsrc/b.rs (1)\n  2: fn d()\n"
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
}

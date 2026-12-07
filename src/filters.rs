//! Filter definitions: declarative TOML specs, loaded from built-ins, the
//! user's config directory, and (opt-in) the current project.

use crate::config::Config;
use crate::shell::Analysis;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Built-in filter packs, compiled into the binary.
pub const BUILTIN: &[(&str, &str)] = &[
    ("git.toml", include_str!("../filters/git.toml")),
    ("rust.toml", include_str!("../filters/rust.toml")),
    ("node.toml", include_str!("../filters/node.toml")),
    ("python.toml", include_str!("../filters/python.toml")),
    ("search.toml", include_str!("../filters/search.toml")),
    ("files.toml", include_str!("../filters/files.toml")),
    ("misc.toml", include_str!("../filters/misc.toml")),
    ("lint.toml", include_str!("../filters/lint.toml")),
    ("build.toml", include_str!("../filters/build.toml")),
    ("infra.toml", include_str!("../filters/infra.toml")),
    ("system.toml", include_str!("../filters/system.toml")),
];

/// Arguments that ask for machine-readable output. Distill never alters
/// those, whatever the filter says.
const MACHINE_OUTPUT_ARGS: &[&str] = &[
    "--porcelain", "--json", "-z", "--null", "-0", "--print0", "--format", "--pretty=format",
    "--output=json", "-ojson", "--template", "--raw",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterFile {
    #[serde(default)]
    pub filter: Vec<FilterSpec>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Command prefixes this filter handles, e.g. `"git status"`, `"pytest"`,
    /// `"python -m pytest"`. Flags between words are skipped when matching.
    pub commands: Vec<String>,
    /// Do not apply when any argument starts with one of these.
    #[serde(default)]
    pub skip_if_args: Vec<String>,
    /// Only apply when some argument starts with one of these (e.g.
    /// `--check`, so `prettier --check` matches but `prettier file.js`,
    /// which prints source code, does not).
    #[serde(default)]
    pub require_args: Vec<String>,
    /// Higher wins when several filters match.
    #[serde(default)]
    pub priority: i32,

    /// Built-in structural processor run before line rules: `grep_group`.
    #[serde(default)]
    pub processor: Option<String>,
    /// Max lines kept per group for `grep_group`.
    #[serde(default)]
    pub group_limit: Option<usize>,

    /// Regex rewrites applied to every line (`$1` style captures).
    #[serde(default)]
    pub replace: Vec<ReplaceRule>,
    /// Lines matching these are removed (protected lines never are).
    #[serde(default)]
    pub drop: Vec<String>,
    /// Lines matching these are merged into a single summary line.
    #[serde(default)]
    pub collapse: Vec<CollapseRule>,
    /// Long runs of matching lines keep their first few lines; the rest is
    /// replaced by a recall pointer with the exact line range.
    #[serde(default)]
    pub elide: Vec<ElideRule>,
    /// When the command succeeds, keep only lines matching these (plus any
    /// protected line); everything else becomes one recall pointer.
    #[serde(default)]
    pub success_keep: Vec<String>,
    /// Extra patterns to protect, on top of the global error patterns.
    #[serde(default)]
    pub keep: Vec<String>,
    /// Protect lines that look like errors, warnings, failures or stack
    /// frames. Turn off for outputs that are data (search results, file
    /// lists), where "error" is just a word in a file name or match.
    #[serde(default = "yes")]
    pub protect_errors: bool,
    /// Lines matching these are never protected, even if they contain an
    /// error-like word (e.g. `test parse_error ... ok`, `0 failed`).
    #[serde(default)]
    pub unprotect: Vec<String>,
    /// Structural lines that must survive the line budget (with one line of
    /// context), matched after `replace` and `processor`: commit headers,
    /// grep file headers. Unlike `keep`, these are not error lines.
    #[serde(default)]
    pub anchor: Vec<String>,

    /// Collapse consecutive identical lines into one with a `(xN)` count.
    #[serde(default = "yes")]
    pub dedupe: bool,
    /// Also fold identical lines that repeat *non-consecutively* (compiler
    /// notes and code frames printed once per error): the first copy stays,
    /// marked `(xN in total)`; later copies are dropped. Unique lines, such
    /// as each error's own `file:line`, are never affected.
    #[serde(default)]
    pub fold_repeats: bool,
    /// Drop the code frame printed under a *warning* (errors keep theirs).
    /// The warning line itself, with file and line, always stays.
    #[serde(default)]
    pub drop_warning_frames: bool,
    /// Unified diffs: keep this many unchanged lines around each change
    /// (git's default is 3), rewriting the `@@` headers so the line numbers
    /// stay exact, as if the diff had been made with `-U<n>`.
    #[serde(default)]
    pub diff_context: Option<usize>,
    /// When output has more lines than this, keep head + tail + protected lines.
    #[serde(default)]
    pub max_lines: Option<usize>,
    #[serde(default)]
    pub head: Option<usize>,
    #[serde(default)]
    pub tail: Option<usize>,
    /// Lines longer than this many characters are cut.
    #[serde(default)]
    pub max_line_len: Option<usize>,
    /// What to do when the command fails: `"filter"` (default) or `"keep_all"`,
    /// which skips drop/collapse rules and only trims noise.
    #[serde(default)]
    pub on_failure: Option<String>,

    /// Where this spec came from (set by the loader).
    #[serde(skip)]
    pub source: String,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaceRule {
    pub pattern: String,
    pub with: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElideRule {
    pub pattern: String,
    /// Runs shorter than this are left alone (default 10).
    #[serde(default)]
    pub min: Option<usize>,
    /// Lines kept at the start of each run (default 3).
    #[serde(default)]
    pub keep: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollapseRule {
    pub pattern: String,
    /// Summary text. Placeholders: `{count}`, `{first}`, `{last}`, and `{1}`
    /// (first capture group of the first matching line).
    pub summary: String,
    /// `"run"` (default) merges consecutive matches; `"all"` merges every
    /// match in the output into one line at the first match's position.
    #[serde(default)]
    pub scope: Option<String>,
    /// Minimum number of lines before collapsing kicks in.
    #[serde(default)]
    pub min: Option<usize>,
    /// Allow collapsing lines that are otherwise protected (e.g. a flood of
    /// identical deprecation warnings).
    #[serde(default)]
    pub force: bool,
}

/// All filters known to Distill, with later sources overriding earlier ones
/// by name.
#[derive(Debug, Default)]
pub struct Registry {
    pub filters: Vec<FilterSpec>,
    pub warnings: Vec<String>,
}

impl Registry {
    pub fn load(cfg: &Config) -> Registry {
        let mut reg = Registry::default();
        for (name, text) in BUILTIN {
            reg.add_text(text, &format!("builtin:{name}"));
        }
        if let Some(dir) = crate::config::config_dir().map(|d| d.join("filters")) {
            reg.add_dir(&dir);
        }
        if cfg.trust_project_filters {
            if let Some(p) = find_project_filters() {
                reg.add_file(&p);
            }
        }
        reg.filters.retain(|f| !cfg.disabled_filters.contains(&f.name));
        reg
    }

    pub fn add_text(&mut self, text: &str, source: &str) {
        match toml::from_str::<FilterFile>(text) {
            Ok(file) => {
                for mut spec in file.filter {
                    spec.source = source.to_string();
                    self.filters.retain(|f| f.name != spec.name);
                    self.filters.push(spec);
                }
            }
            Err(e) => self.warnings.push(format!("{source}: {e}")),
        }
    }

    fn add_file(&mut self, path: &Path) {
        match std::fs::read_to_string(path) {
            Ok(text) => self.add_text(&text, &path.display().to_string()),
            Err(e) => self.warnings.push(format!("{}: {e}", path.display())),
        }
    }

    fn add_dir(&mut self, dir: &Path) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut paths: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        paths.sort();
        for p in paths {
            self.add_file(&p);
        }
    }

    /// Compile every filter's regexes; returns problems found. Not done on
    /// load, so the per-command hook stays fast.
    pub fn validate(&self) -> Vec<String> {
        let mut problems = self.warnings.clone();
        for f in &self.filters {
            if let Err(e) = crate::engine::Compiled::new(f) {
                problems.push(format!("{}: filter `{}`: {e:#}", f.source, f.name));
            }
        }
        problems
    }

    pub fn get(&self, name: &str) -> Option<&FilterSpec> {
        self.filters.iter().find(|f| f.name == name)
    }

    /// Pick the best filter for an analysed command, if any.
    pub fn find(&self, a: &Analysis) -> Option<&FilterSpec> {
        if a.env.iter().any(|(k, v)| k == "DISTILL_RAW" && v != "0") {
            return None;
        }
        if wants_machine_output(&a.words[1..]) {
            return None;
        }
        self.filters
            .iter()
            .filter(|f| f.name != "generic")
            .filter_map(|f| spec_match(f, a).map(|len| (f, len)))
            .max_by_key(|(f, len)| (f.priority, *len))
            .map(|(f, _)| f)
    }
}

fn wants_machine_output(args: &[String]) -> bool {
    let flag = args.iter().any(|w| {
        MACHINE_OUTPUT_ARGS
            .iter()
            .any(|m| w == m || (m.starts_with("--") && w.starts_with(m)))
    });
    let output_kind = args.windows(2).any(|p| {
        p[0] == "-o" && ["json", "yaml", "name"].iter().any(|k| p[1].starts_with(k))
    });
    flag || output_kind
}

/// Returns the number of pattern words matched (more specific = longer).
/// A privacy-safe label for a command: the filter pattern it matched
/// (`"git log"`, `"python -m pytest"`), never its arguments, which can hold
/// file names, search terms, or other sensitive text.
pub fn command_label(spec: &FilterSpec, a: Option<&Analysis>) -> String {
    a.and_then(|a| {
        spec.commands
            .iter()
            .filter_map(|pat| prefix_match(pat, a).map(|n| (n, pat)))
            .max_by_key(|(n, _)| *n)
            .map(|(_, pat)| pat.clone())
    })
    .unwrap_or_else(|| a.map(|a| a.program().to_string()).unwrap_or_else(|| "(command)".into()))
}

fn spec_match(spec: &FilterSpec, a: &Analysis) -> Option<usize> {
    if a.words[1..]
        .iter()
        .any(|w| spec.skip_if_args.iter().any(|s| w.starts_with(s.as_str())))
    {
        return None;
    }
    if !spec.require_args.is_empty()
        && !a.words[1..].iter().any(|w| spec.require_args.iter().any(|s| w.starts_with(s.as_str())))
    {
        return None;
    }
    spec.commands
        .iter()
        .filter_map(|pat| prefix_match(pat, a))
        .max()
}

fn prefix_match(pattern: &str, a: &Analysis) -> Option<usize> {
    let pat: Vec<&str> = pattern.split_whitespace().collect();
    let (first, rest) = pat.split_first()?;
    if a.program() != *first {
        return None;
    }
    // Remaining pattern words must match the next non-flag words, in order.
    let mut args = a.words[1..].iter().filter(|w| !w.starts_with('-') && !w.starts_with('+'));
    for p in rest.iter().filter(|p| !p.starts_with('-')) {
        if args.next()? != p {
            return None;
        }
    }
    Some(pat.len())
}

fn find_project_filters() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        let p = dir.join(".distill").join("filters.toml");
        if p.is_file() {
            return Some(p);
        }
        if dir.join(".git").exists() || !dir.pop() {
            return None;
        }
    }
}

/// Validate a filter file without installing it.
pub fn check_file(path: &Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let file: FilterFile = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let mut names = Vec::new();
    for spec in &file.filter {
        crate::engine::Compiled::new(spec).with_context(|| format!("filter `{}`", spec.name))?;
        names.push(spec.name.clone());
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::analyze;

    fn reg() -> Registry {
        let r = Registry::load(&Config::default());
        let problems = r.validate();
        assert!(problems.is_empty(), "{problems:?}");
        r
    }

    fn pick(cmd: &str) -> Option<String> {
        let r = reg();
        let a = analyze(cmd)?;
        r.find(&a).map(|f| f.name.clone())
    }

    #[test]
    fn builtins_parse_and_match() {
        assert_eq!(pick("git status").as_deref(), Some("git-status"));
        assert_eq!(pick("git --no-pager log -5").as_deref(), Some("git-log"));
        assert_eq!(pick("cargo test --workspace").as_deref(), Some("cargo-test"));
        assert_eq!(pick("python -m pytest -q").as_deref(), Some("pytest"));
        assert_eq!(pick("cd x && npm install").as_deref(), Some("npm-install"));
        assert_eq!(pick("rg -n TODO src").as_deref(), Some("grep"));
    }

    #[test]
    fn never_touches_machine_output_or_raw() {
        assert_eq!(pick("git status --porcelain"), None);
        assert_eq!(pick("git log --pretty=format:%h"), None);
        assert_eq!(pick("DISTILL_RAW=1 git status"), None);
        assert_eq!(pick("vim file.txt"), None);
        assert_eq!(pick("git commit"), None);
    }

    #[test]
    fn new_packs_match_the_right_filter() {
        for (cmd, want) in [
            ("ruff check src", "lint"),
            ("npx eslint .", "lint"),
            ("mypy app", "typecheck"),
            ("prettier --check .", "format-check"),
            ("mvn -q test", "maven"),
            ("./gradlew build", "gradle"),
            ("dotnet test", "dotnet"),
            ("swift test", "swift"),
            ("bundle exec rspec spec/models", "ruby-test"),
            ("vendor/bin/phpunit", "php-test"),
            ("terraform plan", "terraform"),
            ("docker pull postgres:16", "docker-transfer"),
            ("docker compose up -d", "docker-compose-up"),
            ("kubectl apply -f k8s/", "kubectl-apply"),
            ("npx playwright test", "playwright"),
            ("curl -L -o out.tgz https://example.com/x.tgz", "curl-download"),
            ("brew install jq", "package-install"),
            ("pre-commit run --all-files", "pre-commit"),
        ] {
            assert_eq!(pick(cmd).as_deref(), Some(want), "{cmd}");
        }
    }

    #[test]
    fn never_wraps_streams_servers_or_printed_code() {
        for cmd in [
            "docker compose up",              // attached: streams logs forever
            "mvn spring-boot:run",            // a server
            "./gradlew bootRun",              // a server
            "prettier src/a.js",              // prints formatted source code
            "black -c 'x=1'",                 // prints formatted source code
            "curl https://api.example.com/x", // body on stdout
            "curl -sSL https://example.com/install.sh",
            "wget -qO- https://example.com",  // body on stdout
            "kubectl apply -f x.yaml -o json",
            "aws configure",                  // interactive
            "aws ec2 describe-instances --output json",
            "ansible-playbook site.yml --ask-become-pass",
            "sbt",                            // interactive shell
            "top",                            // interactive
        ] {
            assert_eq!(pick(cmd), None, "{cmd} must run untouched");
        }
    }
}

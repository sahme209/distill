//! Distill — lossless, error-safe output compression for AI coding agents.

mod config;
mod engine;
mod filters;
mod gain;
mod hook;
mod init;
mod run;
mod shell;
mod store;
mod tokens;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use config::Config;
use filters::Registry;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "distill", version, about = "Lossless, error-safe output compression for AI coding agents")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a command and print its distilled output (used by the hook)
    Run {
        /// Force a specific filter instead of auto-detecting
        #[arg(long)]
        filter: Option<String>,
        /// The command, as one string or as separate words
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Print a stored full output (the id is in every distilled footer)
    Show {
        id: String,
        /// Only lines A-B (1-based, inclusive), e.g. 120-180
        #[arg(long)]
        lines: Option<String>,
        /// Only lines matching this regex, with line numbers
        #[arg(long)]
        grep: Option<String>,
        #[arg(long)]
        head: Option<usize>,
        #[arg(long)]
        tail: Option<usize>,
    },
    /// Agent hook entry point (reads the hook event JSON on stdin)
    Hook {
        #[arg(value_parser = ["claude"])]
        agent: String,
    },
    /// Show what the hook would turn a command into
    Rewrite {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Distill saved output from a file, as if a command had printed it
    Try {
        /// File with the raw output
        #[arg(long, short)]
        input: PathBuf,
        /// Exit code to simulate
        #[arg(long, default_value_t = 0)]
        exit: i32,
        #[arg(long)]
        filter: Option<String>,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Measure every fixture in a directory (first line `$ <command>`)
    Bench { dir: PathBuf },
    /// Token savings in the terminal
    Gain {
        /// Only the last N days (0 = all time)
        #[arg(long, default_value_t = 30)]
        days: u64,
    },
    /// Write a self-contained HTML savings report
    Report {
        #[arg(long, default_value_t = 30)]
        days: u64,
        #[arg(long, short, default_value = "distill-report.html")]
        out: String,
    },
    /// List filters, or validate a filter file with --check
    Filters {
        #[arg(long)]
        check: Option<PathBuf>,
    },
    /// Install the hook for an agent (currently: claude)
    Init {
        #[arg(value_parser = ["claude"])]
        agent: String,
        /// Remove the hook instead
        #[arg(long)]
        uninstall: bool,
        /// Install even if another rewriting hook (e.g. RTK) is present
        #[arg(long)]
        force: bool,
        /// Only print the settings snippet
        #[arg(long)]
        print: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    let code = match dispatch(cli.cmd) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("distill: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

fn dispatch(cmd: Cmd) -> Result<i32> {
    let cfg = Config::load();
    match cmd {
        Cmd::Run { filter, command } => {
            let reg = Registry::load(&cfg);
            Ok(run::run(&reg, &cfg, &command.join(" "), filter.as_deref()))
        }
        Cmd::Hook { .. } => {
            let reg = Registry::load(&cfg);
            Ok(hook::claude(&reg))
        }
        Cmd::Rewrite { command } => {
            let reg = Registry::load(&cfg);
            let cmd = command.join(" ");
            let filter = shell::analyze(&cmd).and_then(|a| reg.find(&a).map(|f| f.name.clone()));
            match (hook::rewrite(&reg, &cmd), filter) {
                (Some(new), Some(f)) => {
                    println!("{new}");
                    eprintln!("(filter: {f})");
                    Ok(0)
                }
                _ => {
                    println!("{cmd}");
                    eprintln!("(unchanged: no filter applies, or the command is piped/redirected/compound)");
                    Ok(1)
                }
            }
        }
        Cmd::Show { id, lines, grep, head, tail } => show(&id, lines, grep, head, tail),
        Cmd::Try { input, exit, filter, command } => {
            let reg = Registry::load(&cfg);
            let cmd = command.join(" ");
            let raw = std::fs::read(&input).with_context(|| format!("reading {}", input.display()))?;
            let spec = pick(&reg, &cmd, filter.as_deref())?;
            let d = run::distill(&cfg, spec, &raw, exit, false)?;
            print!("{}", d.text);
            eprintln!(
                "filter {} · ~{} → ~{} tokens · {} → {} lines",
                spec.name, d.raw_tokens, d.out_tokens, d.raw_lines, d.out_lines
            );
            Ok(0)
        }
        Cmd::Bench { dir } => bench(&cfg, &dir),
        Cmd::Gain { days } => gain::gain(days).map(|_| 0),
        Cmd::Report { days, out } => gain::report(days, &out).map(|_| 0),
        Cmd::Filters { check } => {
            if let Some(path) = check {
                let names = filters::check_file(&path)?;
                println!("OK: {} filter(s): {}", names.len(), names.join(", "));
                return Ok(0);
            }
            let reg = Registry::load(&cfg);
            for f in &reg.filters {
                println!("{:<14} {:<20} {}", f.name, f.source, f.description);
                if !f.commands.is_empty() {
                    println!("{:<14} {:<20} ↳ {}", "", "", f.commands.join(", "));
                }
            }
            let problems = reg.validate();
            for p in &problems {
                eprintln!("warning: {p}");
            }
            Ok(if problems.is_empty() { 0 } else { 1 })
        }
        Cmd::Init { uninstall, force, print, .. } => {
            if print {
                println!("{}", init::snippet());
                return Ok(0);
            }
            init::claude(uninstall, force).map(|_| 0)
        }
    }
}

fn pick<'a>(reg: &'a Registry, cmd: &str, filter: Option<&str>) -> Result<&'a filters::FilterSpec> {
    let spec = match filter {
        Some(n) => reg.get(n).with_context(|| format!("no filter named {n:?}"))?,
        None => shell::analyze(cmd)
            .and_then(|a| reg.find(&a))
            .or_else(|| reg.get("generic"))
            .context("no filter matches")?,
    };
    Ok(spec)
}

fn show(id: &str, lines: Option<String>, grep: Option<String>, head: Option<usize>, tail: Option<usize>) -> Result<i32> {
    let text = store::load(id)?;
    let clean = engine::normalize(&text);
    let n = clean.len();
    let numbered = lines.is_some() || grep.is_some();
    let (mut a, mut b) = (1usize, n);
    if let Some(spec) = lines {
        let (x, y) = spec.split_once('-').unwrap_or((spec.as_str(), spec.as_str()));
        a = x.trim().parse().context("--lines expects A-B")?;
        b = y.trim().parse().context("--lines expects A-B")?;
        if a == 0 || b < a {
            bail!("--lines expects A-B with 1 <= A <= B");
        }
    }
    if let Some(h) = head {
        b = b.min(a + h - 1);
    }
    if let Some(t) = tail {
        a = a.max(b.saturating_sub(t) + 1);
    }
    let re = grep.map(|g| regex::Regex::new(&g)).transpose().context("bad --grep regex")?;
    for (i, line) in clean.iter().enumerate().skip(a - 1).take(b.saturating_sub(a - 1).min(n)) {
        if i + 1 > b {
            break;
        }
        if re.as_ref().is_some_and(|r| !r.is_match(line)) {
            continue;
        }
        if numbered {
            println!("{:>6}  {line}", i + 1);
        } else {
            println!("{line}");
        }
    }
    Ok(0)
}

fn bench(cfg: &Config, dir: &PathBuf) -> Result<i32> {
    let reg = Registry::load(cfg);
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "txt"))
        .collect();
    paths.sort();
    println!("| Fixture | Command | Filter | Tokens before | Tokens after | Saved | Error lines kept |");
    println!("|---|---|---|---:|---:|---:|---:|");
    let (mut tr, mut to, mut lost) = (0usize, 0usize, 0usize);
    for p in &paths {
        let text = std::fs::read_to_string(p)?;
        let mut body = text.as_str();
        let mut cmd = String::new();
        let mut exit = 0;
        if let Some(rest) = body.strip_prefix("$ ") {
            let (c, r) = rest.split_once('\n').unwrap_or((rest, ""));
            cmd = c.trim().to_string();
            body = r;
        }
        if let Some(rest) = body.strip_prefix("# exit: ") {
            let (c, r) = rest.split_once('\n').unwrap_or((rest, ""));
            exit = c.trim().parse().unwrap_or(0);
            body = r;
        }
        let spec = pick(&reg, &cmd, None)?;
        let d = run::distill(cfg, spec, body.as_bytes(), exit, false)?;
        let compiled = engine::Compiled::new(spec)?;
        let protected = compiled.protected_lines(body);
        let kept = protected
            .iter()
            .filter(|l| {
                let key: String = l.trim().chars().take(60).collect();
                d.text.contains(&key)
            })
            .count();
        lost += protected.len() - kept;
        tr += d.raw_tokens;
        to += d.out_tokens;
        let saved = 100.0 - d.out_tokens as f64 * 100.0 / d.raw_tokens.max(1) as f64;
        println!(
            "| {} | `{}` | {} | {} | {} | {:.0}% | {}/{} |",
            p.file_stem().unwrap().to_string_lossy(),
            cmd,
            spec.name,
            d.raw_tokens,
            d.out_tokens,
            saved,
            kept,
            protected.len()
        );
    }
    println!(
        "| **Total** | | | **{tr}** | **{to}** | **{:.0}%** | |",
        100.0 - to as f64 * 100.0 / tr.max(1) as f64
    );
    Ok(if lost == 0 { 0 } else { 2 })
}

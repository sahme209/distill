# Distill

**Lossless, error-safe output compression for AI coding agents.**

AI coding agents (Claude Code, Codex, Cursor, …) read every byte a shell command
prints, and they pay for it in tokens, context window, and attention. Most of
that output is noise: progress bars, `Compiling foo v1.2.3` ×200, 400 lines of
`test ... ok`, the same directory prefix on every `find` result, git's
`(use "git add <file>..." to ...)` hints.

Distill sits between the agent and the shell. It runs the command, strips the
noise, **keeps every error, warning, failure and stack frame**, and saves the
full output so the agent can pull back any part of it with one command.

```
$ cargo test          # 65 lines of raw output; this is what the agent sees instead
   Compiling calc v0.1.0 (/Users/dev/projects/calc)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.43s
     Running unittests src/lib.rs
running 42 tests
test … 11 passed (names collapsed)
test tests::cents_are_padded ... FAILED
test … 30 passed (names collapsed)
failures:
---- tests::cents_are_padded stdout ----
thread 'tests::cents_are_padded' (351584) panicked at src/lib.rs:50:37:
assertion `left == right` failed
  left: 105
 right: 150
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
failures:
    tests::cents_are_padded
test result: FAILED. 41 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
error: test failed, to rerun pass `--lib`
[distill: ~752 → ~256 tokens (-66%) · full output: distill show 3fa9c1]
```

## Results

Measured with `distill bench fixtures` on 13 recorded outputs (11 real
captures, 2 hand-written in the same shape; see [fixtures/README.md](fixtures/README.md)):

| Fixture | Command | Tokens before | Tokens after | Saved | Error lines kept |
|---|---|---:|---:|---:|---:|
| cargo-build | `cargo build` | 534 | 56 | 90% | – |
| cargo-test-fail | `cargo test` | 752 | 256 | 66% | 5/5 |
| cargo-test-pass | `cargo test` | 389 | 114 | 71% | – |
| find-files | `find … -name "*.rs"` | 7,570 | 1,314 | 83% | – |
| git-log | `git log -n 25` | 8,109 | 2,003 | 75% | – |
| git-show | `git show <sha>` | 6,122 | 4,542 | 26% | – |
| git-status | `git status` | 173 | 72 | 58% | – |
| grep-recursive | `grep -rn "fn new" …` | 12,993 | 4,336 | 67% | – |
| jest-fail | `npx jest --verbose` | 1,161 | 336 | 71% | 4/4 |
| ls-long | `ls -la /opt/homebrew/bin` | 5,758 | 3,333 | 42% | – |
| npm-install | `npm install` | 553 | 73 | 87% | – |
| pip-install | `pip install …` | 1,179 | 251 | 79% | – |
| pytest-fail | `python -m pytest -v` | 3,246 | 323 | 90% | 8/8 |
| **Total** | | **48,539** | **17,009** | **65%** | **17/17** |

- **Every error line survives.** The test suite fails if a single protected
  line goes missing from any fixture, so this can't silently regress.
- **Fast.** The hook decides in a median **8.8 ms** (p90 12 ms) per command,
  including process start, on an Apple-silicon Mac. Filtering itself averages
  about 2 ms.
- Token counts are estimates. A real tokenizer takes too long to load inside
  a per-command hook, so Distill uses a BPE-shaped heuristic.
- Diffs (`git show`) save the least on purpose: changed lines are signal, so
  Distill only removes plumbing headers and budgets very long diffs.

## How it works

```mermaid
flowchart LR
  A[Agent wants to run<br/><code>cargo test</code>] --> H{distill hook}
  H -- "piped, redirected, compound,<br/>machine output, unknown program" --> R[Runs unchanged]
  H -- "known command" --> W["distill run -- 'cargo test'"]
  W --> X[Execute via /bin/sh<br/>stderr merged, exit code kept]
  X --> S[(Full output saved<br/>~/.local/share/distill)]
  X --> P[Filter pipeline]
  P --> O[Distilled output + footer<br/><code>distill show &lt;id&gt;</code>]
```

The pipeline, in order:

1. **Normalize**: strip ANSI colors and resolve `\r` progress bars to their final state.
2. **Protect**: mark error-like lines (`error`, `panicked`, `FAILED`, `Traceback`,
   `E   ` lines, `--> src/x.rs:3`, stack frames, …). Protected lines can't be
   dropped by rules or cut by the line budget.
3. **Process**: structural transforms. `grep_group` prints each file path once
   and caps matches per file. `path_group` prints the shared root once and
   lists files per directory.
4. **Replace / drop / collapse**: declarative regex rules from the filter's TOML.
   Collapse folds runs (or all occurrences) of a pattern into one summary line
   with a count.
5. **Dedupe and squeeze**: `same line (x40)`; collapse blank runs.
6. **Budget**: keep the head and tail, plus every protected line with one line of
   context around it. Each gap becomes an exact pointer:
   `… 84 lines omitted (distill show 3fa9c1 --lines 41-124)`.
7. **Pass-through check**: if the result isn't at least 10% smaller, the
   original output is shown unchanged, with no footer.

Distill **never loses output because of itself**. If a filter fails, the raw
output is printed, and the command's exit code is always passed through.

## What makes it different

Distill was inspired by [RTK](https://github.com/rtk-ai/rtk), which showed
that shell-output compression for agents is worth doing. Distill is a separate
implementation, written from scratch, with different design choices:

| | Distill |
|---|---|
| **Error safety** | A checked guarantee: protected lines survive every rule and budget, and CI fails if a fixture loses one. |
| **Recall** | Every omitted span names its exact line range. `distill show <id> --lines A-B` or `--grep REGEX` fetches just that part, not the whole log again. |
| **Prompt overhead** | None. No instruction file is added to `CLAUDE.md`/`AGENTS.md`; the footer explains itself the moment it appears. |
| **What it rewrites** | Only plain commands it fully understands (optionally after `cd dir &&`). Never pipelines, redirects, subshells, `sudo`, or shell functions/aliases (in Claude Code, `rg` is a shell function!). Never `--json`, `--porcelain`, `-z`, `--format`, or `-o json` output. |
| **Permissions** | The hook only rewrites commands; it never sets `permissionDecision`, so your allow/deny rules work as before. |
| **Filters** | 100% declarative TOML, built-ins included. Override any built-in by name, add your own in `~/.config/distill/filters/`, and test them with `distill try` and `distill bench`. |
| **Repo trust** | Per-project filters (`.distill/filters.toml`) are opt-in, so a repository you clone can't decide what your agent sees. |
| **Escape hatch** | `DISTILL_RAW=1 <cmd>` for one command; `DISTILL_DISABLE=1` for a whole session. |

## Install

Requires Rust 1.87+.

```bash
cargo install --path .
```

If your shell then says `command not found: distill`, add Cargo's bin folder to
your PATH once and open a new terminal:

```bash
echo 'export PATH="$HOME/.cargo/bin:$PATH"' >> ~/.zshrc
```

Hook it into Claude Code (edits `~/.claude/settings.json` and keeps a backup):

```bash
distill init claude
```

If another rewriting hook such as RTK is installed, `init` refuses to stack on
top of it. Two hooks rewriting the same command fight each other. Remove the
other one first, or pass `--force`.

Undo:

```bash
distill init claude --uninstall
```

## Commands

| Command | What it does |
|---|---|
| `distill run -- '<cmd>'` | Run a command and print distilled output (what the hook calls) |
| `distill show <id> [--lines A-B] [--grep RE] [--head N] [--tail N]` | Print stored full output, or a slice of it |
| `distill rewrite '<cmd>'` | Show what the hook would do with a command, and which filter applies |
| `distill gain [--days N]` | Token savings in the terminal, by filter and by project |
| `distill report [-o file.html]` | Self-contained HTML savings report ([sample](docs/sample-report.html)) |
| `distill filters [--check FILE]` | List filters, or validate a filter file |
| `distill try -i out.txt [--exit N] -- '<cmd>'` | Distill saved output as if the command had printed it |
| `distill bench <dir>` | Benchmark a folder of fixtures; exits non-zero if an error line is lost |
| `distill init claude [--uninstall] [--print]` | Install or remove the Claude Code hook |

## Built-in filters

`git status` · `git log`/`reflog` · `git diff`/`show` · `git push/pull/fetch/clone` ·
`git branch/tag/stash list` · `cargo build/check/clippy/doc/install` ·
`cargo test`/`nextest` · `npm/pnpm/yarn/bun install` · `jest`/`vitest`/`mocha`/`npm test` ·
`tsc`/`vite`/`next build`/`eslint` · `pytest` (incl. `python -m`, `uv run`, `poetry run`) ·
`pip`/`uv`/`poetry install` · `rg`/`grep`/`git grep`/`ag`/`ack` · `ls`/`eza` · `find`/`fd` ·
`tree` · `docker build` · `docker ps/images`, `kubectl get/describe` · `docker/kubectl logs` ·
`go test/build/vet` · `make`/`cmake --build`/`ninja`

See them all with `distill filters`. Writing your own takes a few lines of TOML:
see [docs/FILTERS.md](docs/FILTERS.md).

## Configuration

`~/.config/distill/config.toml` (every key optional):

```toml
store = true                  # keep full outputs for `distill show`
retention_days = 7            # stored outputs are pruned after this
min_tokens = 80               # smaller outputs pass through untouched
max_lines = 120               # default line budget
disabled_filters = ["ls"]     # switch built-ins off by name
trust_project_filters = false # load .distill/filters.toml from repos
```

Stored outputs live in `~/.local/share/distill/store/`, readable only by you
(files 0600, folder 0700), and are deleted after `retention_days`. The savings
log records only command names (`git log`), never arguments. Stored outputs
hold whatever the commands printed, so if you work with PHI or secrets, set
`store = false`. See [SECURITY.md](SECURITY.md) for the full data-handling
details.

## Project layout

```
src/
  main.rs      CLI (clap)
  shell.rs     conservative command parser: what is safe to wrap
  filters.rs   TOML filter specs, loading, override order, matching
  engine.rs    the pipeline: normalize → protect → process → rules → budget
  run.rs       executes the command, stores raw output, prints the result
  hook.rs      Claude Code PreToolUse hook
  init.rs      installs/uninstalls the hook in settings.json
  store.rs     recall store, retention, stats log
  gain.rs      terminal and HTML savings reports
  tokens.rs    fast token estimator
filters/       built-in filter packs (embedded at compile time)
fixtures/      recorded command outputs used by `distill bench` and CI
tests/cli.rs   end-to-end tests against the real binary
docs/          design notes, filter guide, sample report
```

## Development

```bash
cargo test                     # 21 unit + end-to-end tests, including the fixture benchmark
cargo clippy --all-targets
cargo run -- bench fixtures    # the results table above
```

## Roadmap

- Hooks for more agents (Codex, Cursor, Gemini CLI) using the same `run` and `show` core
- Streaming mode for long-running commands (today, unknown or streaming commands are left alone)
- Optional exact token counts with a real tokenizer, outside the hook's hot path
- Community filter packs: `distill filters install <url>` with checksum pinning

## License

MIT. See [LICENSE](LICENSE).

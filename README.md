# Distill

**Lossless, error-safe output compression for AI coding agents.**

AI coding agents (Claude Code, Codex, Copilot, Cursor, Gemini CLI, Droid, Trae,
Vibe, Antigravity) read every byte a shell command
prints, and they pay for it in tokens, context window, and attention. Most of
that output is noise: progress bars, `Compiling foo v1.2.3` ×200, 400 lines of
`test ... ok`, the same directory prefix on every `find` result, git's
`(use "git add <file>..." to ...)` hints.

Distill sits between the agent and the shell. It runs the command, strips the
noise, **keeps every error, warning, failure and stack frame**, and saves the
full output so the agent can pull back any part of it with one command.

```
$ cargo test          # 65 lines of raw output; this is what the agent sees instead
     Running unittests src/lib.rs
test … 41 passed (names collapsed)
test tests::cents_are_padded ... FAILED
---- tests::cents_are_padded stdout ----
thread 'tests::cents_are_padded' (351584) panicked at src/lib.rs:50:37:
assertion `left == right` failed
  left: 105
 right: 150
    tests::cents_are_padded
test result: FAILED. 41 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
error: test failed, to rerun pass `--lib`
[distill: -79% of ~752 tokens · full output: distill show 3fa9c1]
```

## Results

Measured with `distill bench fixtures` on 17 recorded outputs (15 real
captures, 2 hand-written in the same shape; see [fixtures/README.md](fixtures/README.md)):

| Fixture | Command | Tokens before | Tokens after | Saved | Error lines kept |
|---|---|---:|---:|---:|---:|
| cargo-build | `cargo build` | 534 | 35 | 93% | – |
| cargo-test-fail | `cargo test` | 752 | 158 | 79% | 5/5 |
| cargo-test-pass | `cargo test` | 389 | 18 | 95% | – |
| find-files | `find … -name "*.rs"` | 7,570 | 1,001 | 87% | – |
| git-log | `git log -n 25` | 8,036 | 1,765 | 78% | – |
| git-show | `git show <sha>` | 6,133 | 3,229 | 47% | – |
| git-status | `git status` | 173 | 44 | 75% | – |
| grep-recursive | `grep -rn "fn new" …` | 12,993 | 4,106 | 68% | – |
| jest-fail | `npx jest --verbose` | 1,161 | 336 | 71% | 4/4 |
| ls-long | `ls -la /opt/homebrew/bin` | 5,758 | 1,339 | 77% | – |
| make-fail | `make` (clang, 12 warnings, 3 errors) | 1,356 | 604 | 55% | 29/29 |
| npm-install | `npm install` | 553 | 73 | 87% | – |
| pip-install | `pip install …` | 1,179 | 134 | 89% | – |
| pytest-fail | `python -m pytest -v` | 3,246 | 323 | 90% | 8/8 |
| swift-build-fail | `swift build` | 2,702 | 713 | 74% | 10/10 |
| swift-error-flood | `swift test` (30 repeated errors) | 18,476 | 3,202 | 83% | 64/64 |
| swift-test-fail | `swift test` | 1,854 | 414 | 78% | 8/8 |
| **Total** | | **72,865** | **17,494** | **76%** | **128/128** |

- **Every error line survives.** The test suite fails if a single protected
  line goes missing from any fixture, so this can't silently regress.
- **Fast.** The hook decides in a median **11 ms** (p90 12 ms) per command,
  including process start, on an Apple-silicon Mac.
- Token counts are estimates. A real tokenizer takes too long to load inside
  a per-command hook, so Distill uses a BPE-shaped heuristic.
- Diffs (`git show`) save the least on purpose: changed lines are signal, so
  Distill keeps every one. It removes plumbing headers, keeps one unchanged
  line around each change (what `git diff -U1` prints, with exact `@@` line
  numbers; pass `-U3` or `-W` yourself to get more), shortens long deleted
  runs, and budgets very long diffs.

### Against RTK

Same inputs, same scoring, RTK 1.3.0. Full method, per-command tables and
where RTK still wins: [docs/COMPARISON.md](docs/COMPARISON.md).

| | Distill | RTK |
|---|---:|---:|
| Tokens saved, recorded outputs (9 comparable) | **81%** | 8% |
| Tokens saved, live commands in a real repo (8) | **86%** | 79% |
| Error lines kept | **116/116** | 109/116 |
| Hook time, median | **11 ms** | 32 ms |
| Changes the command you approved | **never** | often |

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
| **Runs your exact command** | Distill never adds, removes or changes an argument. It only shortens what the command prints. (RTK rewrites many commands, e.g. `pytest -v` → `pytest --tb=short -q -rxX -v`, `jest` → `jest --json`.) |
| **Error safety** | A checked guarantee: protected lines survive every rule and budget, and CI fails if a fixture loses one. |
| **Recall** | Every omitted span names its exact line range. `distill show <id> --lines A-B` or `--grep REGEX` fetches just that part. |
| **Prompt overhead** | None. No instruction file is added to `CLAUDE.md`/`AGENTS.md`; the footer explains itself the moment it appears. |
| **What it wraps** | Only plain commands it fully understands (optionally after `cd dir &&`). Never pipelines, redirects, subshells, `sudo`, shell functions/aliases (in Claude Code, `rg` is a shell function!), servers, watchers, interactive tools, or `--json`/`--porcelain`/`-z`/`--format`/`-o json` output. |
| **Permissions** | The hooks never approve a command, so every agent's allow/ask/deny rules and sandbox apply as before. Agents check their rules against the *rewritten* command, so Distill reads those rules first and leaves a command alone whenever the rewrite would change the verdict: a `deny` on `git push` can't be dodged, and an `allow` on `pip install *` keeps running without a prompt. Rules are read for Claude Code, Codex, Copilot (incl. VS Code auto-approve), Cursor, Gemini CLI and Droid; Trae, Vibe and Antigravity keep theirs where Distill can't read them, so there the rewritten command is what their rules see. |
| **Network** | None. No telemetry, no update checks, no proxy. The only process it starts is `/bin/sh` for your own command. |
| **Filters** | 100% declarative TOML, built-ins included: 55 filters for 171 programs. Override any built-in by name, add your own in `~/.config/distill/filters/`, test them with `distill try` and `distill bench`. |
| **Repo trust** | Per-project filters (`.distill/filters.toml`) are opt-in, so a repository you clone can't decide what your agent sees. |
| **Escape hatch** | `DISTILL_RAW=1 <cmd>` for one command; `DISTILL_DISABLE=1` for a whole session. |

## Install

Requires Rust 1.87+.

```bash
cargo install --git https://github.com/sahme209/distill
```

Or from a clone: `cargo install --path .`

If your shell then says `command not found: distill`, add Cargo's bin folder to
your PATH once and open a new terminal:

```bash
echo 'export PATH="$HOME/.cargo/bin:$PATH"' >> ~/.zshrc
```

Hook it into your agent. Each `init` edits one config file and keeps a
backup next to it:

```bash
distill init claude
```

| Agent | Command | File it edits | Status |
|---|---|---|---|
| Claude Code | `distill init claude` | `~/.claude/settings.json` | stable |
| Codex CLI | `distill init codex` | `~/.codex/hooks.json` (or `$CODEX_HOME`) | stable |
| GitHub Copilot (VS Code, CLI) | `distill init copilot` | `.github/hooks/distill.json` in the current repo | experimental |
| Cursor | `distill init cursor` | `~/.cursor/hooks.json` | experimental |
| Gemini CLI | `distill init gemini` | `~/.gemini/settings.json` | experimental |
| Factory Droid | `distill init droid` | `~/.factory/hooks.json` (or `settings.json` if your hooks live there) | experimental |
| Trae | `distill init trae` | `~/.trae/hooks.json` | experimental |
| Mistral Vibe | `distill init vibe` | `~/.vibe/hooks.toml` | experimental |
| Google Antigravity | `distill init antigravity` | plugin in `~/.gemini/config/plugins/distill/` | experimental |

"Experimental" means the hook follows the agent's documented protocol and is
covered by tests, but hasn't been tried in that agent by hand yet. With
Gemini CLI, you'll be asked to confirm each rewritten command, because
Distill never tells an agent to approve one.

If another rewriting hook such as RTK is installed, `init` refuses to stack on
top of it. Two hooks rewriting the same command fight each other. Remove the
other one first, or pass `--force`. `--print` shows the snippet without
writing anything.

Undo:

```bash
distill init claude --uninstall
```

## Commands

| Command | What it does |
|---|---|
| `distill run -- '<cmd>'` | Run a command and print distilled output (what the hook calls) |
| `distill show <id> [--lines A-B] [--grep RE] [--head N] [--tail N]` | Print stored full output, or a slice of it |
| `distill rewrite [--agent A] '<cmd>'` | Show what the hook would do with a command, which filter applies, and whether a permission rule keeps it unchanged |
| `distill gain [--days N]` | Token savings in the terminal, by filter and by project |
| `distill report [-o file.html]` | Self-contained HTML savings report ([sample](docs/sample-report.html)) |
| `distill filters [--check FILE]` | List filters, or validate a filter file |
| `distill try -i out.txt [--exit N] -- '<cmd>'` | Distill saved output as if the command had printed it |
| `distill bench <dir> [--compare DIR --label NAME]` | Benchmark a folder of fixtures, optionally against another tool's outputs; exits non-zero if an error line is lost |
| `distill init <agent> [--uninstall] [--print]` | Install or remove the hook for `claude`, `codex`, `copilot`, `cursor`, `gemini`, `droid`, `trae`, `vibe` or `antigravity` |

## Built-in filters

55 filters covering 171 programs. See them all with `distill filters`.

- **Git:** `status` · `log`/`reflog` · `diff`/`show` · `push/pull/fetch/clone` · `branch/tag/stash list`
- **Rust, Go, C/C++, Swift, Apple:** `cargo build/check/clippy/test/nextest` · `go test/build/vet` ·
  `make`/`cmake --build`/`ninja` · `gcc`/`clang`/`cc` · `ctest` · `swift build/test` · `xcodebuild`
- **JavaScript:** `npm/pnpm/yarn/bun install` · `jest`/`vitest`/`mocha`/`npm test` · `playwright test` ·
  `tsc`/`vite`/`next build` · `eslint`/`biome`/`oxlint` · `turbo`/`nx`/`lerna` · `deno test/check/lint`
- **Python:** `pytest` (incl. `python -m`, `uv run`, `poetry run`) · `pip`/`uv`/`poetry` install ·
  `ruff`/`flake8`/`pylint` · `mypy`/`pyright`/`ty` · `tox`/`nox`/`hatch` · `pre-commit`
- **JVM and .NET:** `mvn`/`mvnw` · `gradle`/`./gradlew` · `sbt` · `dotnet build/test/restore/publish`
- **Ruby, PHP, Elixir:** `rspec`/`rails test`/`rake test` · `rubocop` · `bundle install` · `phpunit`/`pest`/`paratest` ·
  `phpstan` · `composer install` · `mix compile/test`
- **Formatters (check mode only):** `prettier --check` · `black --check` · `ruff format --check` · `cargo fmt --check` · `gofmt -l` · …
- **Infra and cloud:** `terraform`/`tofu`/`terragrunt` plan/apply/init · `helm` · `pulumi` · `ansible-playbook` ·
  `docker build/pull/push` · `docker compose up -d/down` · `kubectl get/describe/apply/logs` · `aws`/`az`/`gcloud`/`gh` listings
- **System:** `rg`/`grep`/`git grep`/`ag`/`ack` · `ls`/`eza` · `find`/`fd` · `tree` · `curl -o` · `wget`/`rsync`/`scp` ·
  `ps`/`df`/`du`/`lsof` · `brew`/`apt`/`dnf` install · `systemctl status`

Writing your own takes a few lines of TOML: see [docs/FILTERS.md](docs/FILTERS.md).

## Configuration

`~/.config/distill/config.toml` (every key optional):

```toml
store = true                  # keep full outputs for `distill show`
retention_days = 7            # stored outputs are pruned after this
min_tokens = 80               # smaller outputs pass through untouched
max_lines = 120               # default line budget
disabled_filters = ["ls"]     # switch built-ins off by name
trust_project_filters = false # load .distill/filters.toml from repos
relay_allow_rules = false     # see below
```

`relay_allow_rules`: when one of *your own* allow rules matches the original
command but not `distill run -- …`, Distill normally leaves that command
alone, so it keeps running without a prompt but isn't shortened. With this on,
Distill rewrites it and tells the agent the command is allowed, citing your
rule. Off by default, because it means the hook sends an approval.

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
  hook.rs      agent hooks: one reply format per agent (9 agents)
  permissions.rs  reads each agent's allow/ask/deny rules; skips rewrites that would change a verdict
  init.rs      installs/uninstalls a hook in each agent's config file
  store.rs     recall store, retention, stats log
  gain.rs      terminal and HTML savings reports
  tokens.rs    fast token estimator
filters/       built-in filter packs (embedded at compile time)
fixtures/      recorded command outputs used by `distill bench` and CI
scripts/       compare-rtk.sh: reproduce docs/COMPARISON.md
tests/cli.rs   end-to-end tests against the real binary
docs/          design notes, filter guide, RTK comparison, sample report
```

## Development

```bash
cargo test                     # 49 unit + end-to-end tests, including the fixture benchmark
cargo clippy --all-targets
cargo run -- bench fixtures    # the results table above
```

## Roadmap

- Try the experimental hooks (Copilot, Cursor, Gemini CLI, Droid, Trae, Vibe, Antigravity) in each agent by hand and mark them stable
- Real-output fixtures for the JVM, .NET, Ruby, PHP and infra filters (today they are tested on matching rules only)
- Streaming mode for long-running commands (today, servers, watchers and unknown streaming commands are left alone)
- Optional exact token counts with a real tokenizer, outside the hook's hot path
- Community filter packs: `distill filters install <url>` with checksum pinning

## License

MIT. See [LICENSE](LICENSE).

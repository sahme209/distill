# Distill vs RTK, measured

[RTK](https://github.com/rtk-ai/rtk) is the established tool in this space
and the inspiration for Distill. This page compares the two on the same
inputs, with the method spelled out so anyone can rerun it. Measured on
2026-12-03 with **Distill 0.1.0** and **RTK 1.3.0** (Homebrew), on an
Apple-silicon Mac.

## Summary

| | Distill | RTK |
|---|---:|---:|
| Tokens saved, recorded outputs (9 comparable fixtures) | **78%** | 8% |
| Tokens saved, live commands (8 commands in a real repo) | **84%** | 79% |
| Tokens saved, both sets combined (81,650 tokens of raw output) | **82%** | 55% |
| Error lines kept, comparable fixtures | **116 / 116** | 109 / 116 |
| Hook decision time, median (p90) | **11 ms** (14 ms) | 37 ms (41 ms) |
| Binary size | **2.5 MB** | 12.8 MB |
| Changes the command the agent asked for | **never** | often (see below) |

Where RTK is ahead, honestly:

- **Tighter on some commands.** RTK is shorter on `cargo build`, `cargo test`,
  `make`, `find`, `ls -la`, `git status` and `git show`. Part of that is that
  it hides entries (for example, it showed 50 of 91 files for `find` and 52 of
  141 entries for `ls`, with the rest behind `rtk recall`), while Distill
  lists every file and only budgets lines. Part of it is real: its
  hand-written Cargo parser is very compact.
- **Breadth and depth.** RTK has 61 dedicated per-tool commands plus 62 TOML
  filters, many with hand-written parsers. Distill has 54 rule-based filters
  matching 171 programs; the filters added in this release are tested on real
  output for Cargo, Git, Make/clang, Swift, pip and file listings, and on
  synthetic tests for the rest.
- **More agents.** RTK supports 10 agents. Distill supports Claude Code and
  Codex (stable) and Copilot, Cursor and Gemini CLI (experimental).
- **Maturity.** RTK has a large user base and years of real-world bug fixes.
  It also verifies its hook file with a SHA-256 checksum and reads your
  permission rules; Distill does neither.

## Where Distill is ahead, and why it matters

1. **It never changes your command.** The agent asked for `pytest -v`; with
   RTK it runs `pytest --tb=short -q -rxX -v`. `jest --verbose` becomes
   `jest --no-watch --json --verbose`, `git status` runs twice (once with
   `--porcelain -b`), `find` gets `-print0`, `grep` gets `--null`, `git log`
   gets a custom `--pretty` format, and `git show` runs five git commands.
   Distill runs exactly what was approved and only shortens what it prints.
2. **It keeps every error line.** On the comparable fixtures RTK dropped 7 of
   116 error lines: two from a failing `cargo test` (the `FAILED` test line
   and `error: test failed, to rerun pass --lib`) and five compiler warnings
   from `make` (it cut the start of the output). Distill's test suite fails if
   a single protected line goes missing.
3. **It covers installs and long outputs RTK leaves raw.** `npm install` is
   not rewritten by RTK at all; `pip install` and `swift build/test` came back
   unchanged (0-14% saved). Distill saved 74-87% on these.
4. **Big diffs.** On a `git diff` with a 1,971-line deleted file, Distill kept
   the first lines of the deletion plus an exact pointer to the rest (99%
   saved); RTK kept 100 deleted lines (93%).
5. **Repeated compiler errors.** One name clash in Swift produced 30
   near-identical error blocks (18,476 tokens). Distill folds identical notes
   and code frames while keeping all 30 unique `file:line: error` lines (83%
   saved); RTK passed it through.
6. **Never approves anything.** Distill's hooks never send an approval.
   (Codex is the one exception at the protocol level: it rejects a rewrite
   unless the hook says `permissionDecision: "allow"`, and it runs its own
   approval and sandbox checks on the rewritten command afterwards. See
   `src/hook.rs`.) RTK's hooks send `allow` when the command matches one of
   your allow rules.
7. **Nothing to review on the network side.** Distill contains no networking
   code. RTK's telemetry is opt-in, but it ships an LLM proxy and other
   network features, which is more for a security team to review.
8. **No prompt overhead.** `rtk init -g` adds an `RTK.md` instruction file
   referenced from `CLAUDE.md`, which costs tokens on every session. Distill
   adds nothing to the prompt.

## Method

### Recorded outputs (`scripts/compare-rtk.sh`)

For every fixture in `fixtures/`, the script asks RTK what its own hook would
run (`rtk rewrite "<command>"`), then runs exactly that with stand-in
programs on `PATH` (`cargo`, `git`, `make`, `swift`, …) that print the
recorded output and exit with the recorded code. RTK's real filter code
processes the same bytes Distill does.

The stand-ins log the arguments RTK passes. If RTK added its own flags or ran
extra commands, the recorded output would not match what that command really
prints, which would be unfair to RTK, so the script marks the fixture **not
comparable** and leaves it out. That excluded `find`, `git log`, `git show`,
`git status`, `grep`, `ls`, `jest` and `pytest`. Those commands were measured
live instead (below), except `jest` and `pytest`, which aren't installed on
this machine.

| Fixture | Raw | Distill | RTK | Errors kept: Distill | RTK |
|---|---:|---:|---:|---:|---:|
| cargo build | 534 | 56 (90%) | 36 (93%) | – | – |
| cargo test (1 failure) | 752 | 212 (72%) | 144 (81%) | 5/5 | 3/5 |
| cargo test (all pass) | 389 | 49 (87%) | 16 (96%) | – | – |
| make (12 warnings, 3 errors) | 1,356 | 1,036 (24%) | 906 (33%) | 29/29 | 24/29 |
| npm install | 553 | 73 (87%) | 553 (0%, not rewritten) | – | – |
| pip install | 1,179 | 251 (79%) | 1,179 (0%) | – | – |
| swift build (type error) | 2,702 | 713 (74%) | 2,337 (14%) | 10/10 | 10/10 |
| swift test (30 repeated errors) | 18,476 | 3,202 (83%) | 18,476 (0%) | 64/64 | 64/64 |
| swift test (1 failure) | 1,854 | 414 (78%) | 1,854 (0%) | 8/8 | 8/8 |
| **Total** | **27,795** | **6,006 (78%)** | **25,501 (8%)** | **116/116** | **109/116** |

### Live commands

Run in a clone of [ripgrep](https://github.com/BurntSushi/ripgrep) (300
commits) with a few local edits, each command once raw, once as
`rtk <command>` and scored with `distill bench --compare`:

| Command | Raw | Distill | RTK |
|---|---:|---:|---:|
| `find crates -name '*.rs'` | 1,164 | 598 (49%) | 309 (73%) |
| `git diff` (one 1,971-line deletion) | 37,640 | 265 (99%) | 2,565 (93%) |
| `git log --stat -n 10` | 1,963 | 1,391 (29%) | 1,963 (0%) |
| `git log -n 25` | 3,174 | 1,218 (62%) | 1,352 (57%) |
| `git show <sha>` | 338 | 298 (12%) | 284 (16%) |
| `git status` | 182 | 64 (65%) | 43 (76%) |
| `grep -rn 'fn new' crates` | 3,495 | 2,814 (19%) | 3,495 (0%) |
| `ls -la /opt/homebrew/bin` | 5,899 | 1,765 (70%) | 1,480 (75%) |
| **Total** | **53,855** | **8,413 (84%)** | **11,491 (79%)** |

The `git diff` row carries a lot of the total. Without it, Distill saves 50%
and RTK 45%.

### Scoring

- **Tokens:** Distill's estimator (`src/tokens.rs`) for both tools, on the
  exact text each prints, including Distill's footer and RTK's recall hints.
  It is a heuristic, not a real tokenizer; both sides are measured the same way.
- **Error lines:** the lines Distill's protect patterns mark in the raw
  output (errors, warnings, failures, panics, stack frames). A line counts as
  kept if its first 60 characters appear in the tool's output, after removing
  colour codes. This is Distill's own definition of "important", which is a
  bias in Distill's favour; the dropped lines listed above were checked by hand.
- **Hook time:** 300 runs each of `distill hook claude` and `rtk hook claude`
  on the same `git status` event, alternating, wall clock including process
  start.

### Reproduce

```bash
cargo install --path .
```
```bash
scripts/compare-rtk.sh fixtures
```

# Security and data handling

This page is for security reviewers and for teams working with sensitive data
(PHI, PII, credentials).

## What Distill does

Distill is a local command-line program. An AI coding agent (Claude Code,
Codex, and experimentally Copilot, Cursor, Gemini CLI, Factory Droid, Trae,
Mistral Vibe and Google Antigravity) calls it through a
pre-tool hook before running a shell command. For known commands (git, test
runners, builds, linters, installers, search, file listings), it rewrites
`cmd` to `distill run -- 'cmd'`. Distill runs exactly that command, with no
arguments added or removed, shortens the output, and prints the result, which
is what the agent then reads.

## Data flow

```
Claude Code ──(command text)──> distill hook ──(rewritten command)──> Claude Code
Claude Code ──runs──> distill run ──runs──> /bin/sh -c cmd
                         │
                         ├── prints shortened output ──> Claude Code ──> model provider
                         └── saves full output locally (optional, 7 days)
```

- **Network:** none. Distill opens no sockets, makes no HTTP calls, and has no
  telemetry, update checks, or crash reporting. You can verify this in the
  source: the only external process it starts is `/bin/sh` for the user's own
  command.
- **What leaves the machine:** nothing from Distill. Claude Code sends command
  output to its model provider as it always does. Distill only makes that
  output shorter, so it reduces what is sent, but it does **not** detect or
  remove sensitive data. If a command prints PHI, the shortened output can
  still contain it.

## Data stored on disk

All data lives under `~/.local/share/distill/` (or `$XDG_DATA_HOME/distill`).

| File | Contents | Permissions | Retention |
|---|---|---|---|
| `store/<id>.log` | Full raw output of a shortened command | `0600` in a `0700` folder | 7 days (`retention_days`), then deleted |
| `stats.jsonl` | Per command: time, filter name, command name only (e.g. `git log`), exit code, token counts, project folder name | `0600` | 90 days |

- **No arguments are logged.** The savings log records `grep`, never `grep
  'patient name' file.csv`.
- Stored outputs are plain text, so they're protected by file permissions and
  by full-disk encryption (FileVault on macOS), not by Distill.

## Recommended settings for sensitive work

If you run commands that may print PHI or secrets, turn off local storage in
`~/.config/distill/config.toml`:

```toml
store = false        # don't keep full outputs on disk
```

To skip Distill for a single command, run `DISTILL_RAW=1 <command>`. To skip
it for a whole session, set `DISTILL_DISABLE=1`.

## Safety properties

- **It can't approve or run anything on its own.** By default the hooks
  never approve a command, so each agent's allow, ask and deny rules apply
  exactly as before. One protocol detail: Codex rejects a rewrite unless the hook
  answers `permissionDecision: "allow"`. In Codex that field only accepts
  the rewritten input; Codex's own approval policy and sandbox still run on
  the rewritten command afterwards (verified in Codex's source,
  `codex-rs/core/src/tools/registry.rs`). For Gemini CLI, Distill answers
  `ask_user`, so you confirm each rewritten command. Antigravity's protocol
  needs `decision: "allow"` on every reply; there it means "don't block",
  and Antigravity's own permission check runs afterwards.
- **Your permission rules keep working.** Agents match their allow, ask and
  deny rules against the command the hook hands back, so a plain rewrite
  could slip past a `deny` on `git push` or turn an allowed command into a
  prompt. Before rewriting, Distill reads the agent's rules and compares the
  verdict for the original and the rewritten command; if they differ, the
  command runs unchanged. Sources: Claude Code (managed, user, project and
  local `settings.json`), Copilot (the same, plus VS Code
  `chat.tools.terminal.autoApprove`), Codex (`rules/*.rules`), Cursor
  (`cli-config.json`, `.cursor/cli.json`), Gemini CLI (`tools.exclude`,
  `tools.allowed`, …) and Droid (`commandAllowlist`, `commandDenylist`). If
  any of these files exists but can't be read or parsed, Distill doesn't
  rewrite at all (fails closed). Trae, Vibe and Antigravity keep no rules in
  files Distill can read, so there their rules see the rewritten command.
  `distill rewrite --agent <agent> '<cmd>'` shows the decision.
- **Approvals are opt-in.** Apart from the protocol details above, a hook
  only ever sends an approval when you set `relay_allow_rules = true`, and
  then only when your own allow rule matches the original command.
- **It runs your exact command.** No flags are added, removed or changed.
- **It wraps conservatively.** It never wraps pipelines, redirects, `;`, `&`,
  subshells, command substitution, `sudo`, `eval`, multi-line scripts, shell
  functions or aliases, or commands asking for machine-readable output
  (`--json`, `--porcelain`, `-z`, `--format`, `-o json`). Servers, watchers
  and interactive tools (`docker compose up` without `-d`,
  `mvn spring-boot:run`, `aws configure`, `top`) and commands that print a
  response body or source code (`curl URL`, `prettier file.js`) are left
  alone; the test suite checks a list of these.
- **It doesn't change behavior.** The exit code, working directory,
  environment and stdin are preserved. If Distill fails or hits an internal
  error, the raw output is printed instead.
- **Errors are kept.** Lines that look like errors, warnings, failures or
  stack traces are protected from removal. The test suite checks this on
  every fixture.
- **Repositories can't change it.** Filters inside a project folder are
  ignored unless the user enables `trust_project_filters`.

## Supply chain

- Written in Rust with no `unsafe` code in this project.
- Direct dependencies: `anyhow`, `clap`, `regex`, `serde`, `serde_json`,
  `toml`. All are widely used, and all versions are pinned in `Cargo.lock`.
- Every dependency is MIT, Apache-2.0 or Unlicense licensed.
- `cargo audit` (RustSec advisory database): no known vulnerabilities as of
  2026-12-03. Re-run it before each release:

  ```bash
  cargo install cargo-audit
  ```
  ```bash
  cargo audit
  ```

## Reporting a problem

Contact the maintainer directly, or open an issue in this repository.

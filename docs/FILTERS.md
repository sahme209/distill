# Writing filters

A filter is a TOML table. Put files in `~/.config/distill/filters/*.toml`.
A filter with the same `name` as a built-in replaces it.

```toml
[[filter]]
name = "terraform-plan"
description = "Fold refresh chatter, keep the plan and every error"
commands = ["terraform plan", "tofu plan"]

# Rewrite lines (regex, $1-style captures)
replace = [{ pattern = '^\s+# (\S+) will be (\w+)', with = "  $2: $1" }]

# Remove lines. Error-like lines are never removed.
drop = ['^\s*$', 'Reading\.\.\.$']

# Fold noisy lines into one summary line
collapse = [
  { pattern = 'Refreshing state\.\.\.', summary = "({count} resources refreshed)", scope = "all", min = 3 },
]

max_lines = 150   # line budget; head/tail default to 1/2 and 1/4 of it
```

Check it, then try it on real output:

```bash
distill filters --check ~/.config/distill/filters/terraform.toml
terraform plan > /tmp/plan.txt 2>&1
distill try -i /tmp/plan.txt -- 'terraform plan'
```

## Reference

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | required | Unique name. Reusing a built-in's name overrides it. |
| `description` | string | `""` | Shown by `distill filters`. |
| `commands` | list | required | Command prefixes, such as `"git status"` or `"python -m pytest"`. Flags between words are skipped when matching, so `git --no-pager log` matches `"git log"`. |
| `skip_if_args` | list | `[]` | Don't apply if any argument starts with one of these. Use it for watchers, servers and interactive modes (`--watch`, `spring-boot:run`, `configure`). |
| `require_args` | list | `[]` | Only apply if some argument starts with one of these. `prettier --check` should be distilled, but `prettier file.js` prints source code and must not be. |
| `priority` | int | `0` | Higher wins when several filters match. Otherwise the longest match wins. |
| `processor` | string | none | `"grep_group"` (group consecutive `file:line:text` rows under one header per file; other lines stay where they are), `"path_group"` (group paths by directory; directories with several files of one extension print `(N × .rs): a b c`), `"git_status"` (long `git status` → short `XY path` lines plus the branch line; conflicts are protected) or `"git_log"` (`git log`/`git show` commit headers on one line: `<short hash> <decorations> <subject> (<author>, <date>)`; no e-mail addresses). `grep_group` also prints a long directory prefix shared by every file once, and leaves a file with a single match as `path:line: text`. |
| `diff_context` | number | none | Unified diffs: keep this many unchanged lines around each change and rewrite the `@@` headers so line numbers stay exact (the output equals `git diff -U<n>`). The built-in `git-diff` uses 1; an explicit `-U`/`--unified`/`-W` switches to `git-diff-context`, which keeps what you asked for. |
| `group_limit` | int | `8` | Matches kept per file for `grep_group`. |
| `replace` | list of `{pattern, with}` | `[]` | Regex rewrite applied to every line. |
| `drop` | list | `[]` | Remove matching lines (except protected ones). |
| `elide` | list | `[]` | `{pattern, min = 10, keep = 3}`. A run of `min`+ matching lines keeps its first `keep` lines, then an exact pointer: `… 1967 lines omitted (distill show 3fa9c1 --lines 9-1975)`. Used for long deleted hunks in diffs. Protected lines are never elided. |
| `success_keep` | list | `[]` | When the command exits 0, keep only matching lines plus protected ones; the footer points to the full output. `cargo test` that passes becomes its `test result:` line. A failing run is never trimmed this way. |
| `drop_warning_frames` | bool | `false` | Drop the code frame (`  12 |     code`, `^~~~`, `= note:`) printed under a *warning*. The warning line itself, and every frame under an error, stay. |
| `fold_repeats` | bool | `false` | Identical lines that repeat anywhere in the output (the same note or code frame printed once per error) keep their first copy, marked `(xN in total)`. Every unique line, such as each error's own `file:line`, stays. |
| `collapse` | list | `[]` | `{pattern, summary, scope = "run" or "all", min = 2, force = false}`. Placeholders: `{count}`, `{first}`, `{last}`, `{1}`. `force` lets a rule fold protected lines (for example, 50 identical deprecation warnings). |
| `keep` | list | `[]` | Extra patterns to protect. |
| `unprotect` | list | `[]` | Lines that look like errors but aren't (`test parse_error ... ok`, `0 failed`). |
| `anchor` | list | `[]` | Structural lines kept through the line budget with one line of context, matched after `replace`/`processor` (commit headers, grep file headers). Not counted as error lines. |
| `protect_errors` | bool | `true` | Turn off for data output (search results, file lists) where "error" is just part of a name. |
| `dedupe` | bool | `true` | `line (xN)` for consecutive repeats. |
| `max_lines`, `head`, `tail` | int | config | Line budget. Protected lines in the middle are kept, up to 3× the budget. |
| `max_line_len` | int | `400` | Longer lines are cut, with a `…[+N chars]` marker. Protected lines get twice this. |
| `on_failure` | string | `"filter"` | `"keep_all"` skips drop and collapse rules when the command exits non-zero. |

## Precedence

1. Built-ins (compiled into the binary)
2. `~/.config/distill/filters/*.toml`, in alphabetical order
3. `.distill/filters.toml` in the current repository, only if
   `trust_project_filters = true`

## Rules Distill always applies, whatever a filter says

- Output with machine-readable flags (`--json`, `--porcelain`, `-z`,
  `--format…`, `-o json`, …) is never touched.
- Commands with pipes, redirects, `;`, `&`, subshells, command substitution or
  `sudo` are never wrapped.
- Programs that aren't real executables on `PATH` (shell functions, aliases)
  are never wrapped.
- Distill never adds, removes or changes an argument. The command that runs
  is the command the agent asked for.
- Outputs below `min_tokens`, or ones that would shrink by less than 10%, pass
  through unchanged.

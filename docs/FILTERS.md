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
| `skip_if_args` | list | `[]` | Don't apply if any argument starts with one of these. |
| `priority` | int | `0` | Higher wins when several filters match. Otherwise the longest match wins. |
| `processor` | string | none | `"grep_group"` (group `file:line:text` by file) or `"path_group"` (group paths by directory). |
| `group_limit` | int | `8` | Matches kept per file for `grep_group`. |
| `replace` | list of `{pattern, with}` | `[]` | Regex rewrite applied to every line. |
| `drop` | list | `[]` | Remove matching lines (except protected ones). |
| `collapse` | list | `[]` | `{pattern, summary, scope = "run" or "all", min = 2, force = false}`. Placeholders: `{count}`, `{first}`, `{last}`, `{1}`. `force` lets a rule fold protected lines (for example, 50 identical deprecation warnings). |
| `keep` | list | `[]` | Extra patterns to protect. |
| `unprotect` | list | `[]` | Lines that look like errors but aren't (`test parse_error ... ok`, `0 failed`). |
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
- Outputs below `min_tokens`, or ones that would shrink by less than 10%, pass
  through unchanged.

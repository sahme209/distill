# Design notes

## Goals, in priority order

1. **Never make the agent worse.** A wrong summary costs more than the tokens
   it saves: the agent retries, guesses, or misses the failing test. So errors
   are protected, uncertainty means pass-through, and the full output is
   always one command away.
2. **Never break the command.** Same exit code, same working directory, same
   environment, same stdin. If Distill can't be sure that wrapping is
   transparent, it doesn't wrap.
3. **Be cheap.** The hook runs before *every* shell command, so it must decide
   in milliseconds and add nothing to the prompt.
4. **Be extensible without Rust.** Filters are data, not code.

## Key decisions

### Rewrite, don't intercept

Claude Code's `PreToolUse` hook can return `updatedInput`. Distill uses that to
turn `cargo test` into `distill run -- 'cargo test'`. The alternative, post-
processing tool results, isn't available for built-in tools, and rewriting
keeps the whole mechanism visible: the agent and the user both see exactly
what ran.

The hook never approves a command. Approving commands is not a compression
tool's job. Codex, Copilot, Cursor and Gemini CLI have similar pre-tool hooks
with their own JSON shapes; `hook::respond` is one pure function per agent,
unit-tested against each shape. The only `allow` Distill ever sends is the one
Codex requires before it will accept a rewritten input, and Codex still
applies its own approval and sandbox to the result.

### Never change the command

Some tools get shorter output by adding flags (`pytest -q`, `jest --json`,
`git status --porcelain`). Distill doesn't. The agent and the user approved a
specific command; that is what runs. All shortening happens on the output,
and the full output is always one `distill show` away.

### Elide, don't drop

`drop` rules are for pure noise. For long runs that might matter (a deleted
file in a diff, passing output after a successful build) Distill uses
`elide` and `success_keep`, which leave an exact recall pointer in place of
what they remove. `fold_repeats` handles compiler error floods: identical
notes and code frames keep one copy with a count, and every unique
`file:line: error` stays.

### Conservative parsing (`shell.rs`)

Distill accepts a command only if it is a plain word list, optionally after
`VAR=value` assignments and `cd dir &&` prefixes. Anything else is refused:
`|`, `;`, `&`, `<`, `>`, `$(…)`, backticks, braces, comments, `sudo`,
`eval`, multi-line scripts.

Refusing pipelines is deliberate. When an agent writes `git log | head -20`, it
has already chosen how to shape the output, and inserting a filter in front of
`head` changes what `head` sees.

`distill run` executes through a fresh `/bin/sh`, which doesn't have the agent
shell's functions and aliases. In Claude Code, `rg` is a shell function that
calls a bundled binary, and `/bin/sh -c rg` would fail. So the hook checks
that the program is a real executable on `PATH` before wrapping.

### Protected lines

A single case-insensitive regex marks lines that must survive: error words,
`error[E0308]`, `-->` compiler pointers, `^^^` carets, pytest `E   ` lines,
`at foo (file:12)` stack frames, "not found", "cannot", "unable to". Filters
can add patterns (`keep`), remove false positives (`unprotect`: `test
parse_error ... ok`), or switch protection off for data output where "error"
is just a word (`grep` results, file lists).

Protected lines bypass `drop` rules and the line budget. The budget keeps them
with one line of context, up to 3× the budget, so a flood of 10,000 warnings
still can't blow up the context. Every omitted span is marked with its exact
line range.

`distill bench` checks the guarantee: it lists each fixture's protected raw
lines and verifies that each one appears in the output. CI runs it.

### Line provenance

Every output line carries the number of the raw line it came from. That is
what makes `… 84 lines omitted (distill show 3fa9c1 --lines 41-124)` exact,
and it is why recall can return a slice instead of the whole log.

### Token estimation

Loading a real BPE vocabulary takes tens of milliseconds, which is too much
per command. `tokens.rs` counts words, digit groups, punctuation runs,
indentation and newlines the way BPE tokenizers tend to split them. Numbers are
always labelled as estimates (`~`).

### Storage

- `store/<id>.log`: raw bytes, 24-bit hex id, created with `create_new` so ids
  never collide silently.
- `stats.jsonl`: an append-only line per command. JSONL needs no database
  dependency, appends are atomic enough for single lines, and it's easy to
  inspect.
- The directory is mode 0700. Pruning runs at most every 6 hours, triggered by
  normal use, so there's no daemon.

### Fail-safe execution

`run.rs` captures stdout+stderr through one pipe (`{ cmd; } 2>&1`), so the
interleaving matches what the agent would have seen. If filtering fails for
any reason, the raw bytes are printed. Output above 64 MB is truncated in
memory; the command itself is never interrupted.

## Known limits

- Commands that stream forever (`tail -f`, dev servers, watch modes) aren't
  matched by built-ins, and `skip_if_args` excludes `-f`/`--follow`/`--watch`
  where needed. A filter that matched a streaming command would buffer its
  output until it exits.
- A shell function that shadows a real program with the same name (for
  example, a `git` wrapper function) is bypassed when wrapped.
- Token counts are estimates. Use them to compare, not to bill.

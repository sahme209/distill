Fixtures are real command output captured on macOS, with home and temporary
paths replaced by `/Users/dev` and author names and e-mails in `git-log` and
`git-show` replaced by placeholders.

Two are hand-written in the shape of real tool output because the npm
registry was unreachable when they were recorded: `npm-install.txt` and
`jest-fail.txt`.

| Fixture | How it was produced |
|---|---|
| `make-fail.txt` | `make` on a 14-file C project with `-Wall -Wextra`: 12 warnings, 3 errors (Apple clang) |
| `swift-build-fail.txt` | `swift build` with a real type error; includes the 30 KB `Failed frontend command` line |
| `swift-error-flood.txt` | `swift test` where one name clash produces 30 near-identical error blocks |
| `swift-test-fail.txt` | `swift test` with 31 XCTest cases, one failing assertion |
| the rest | see the command on each file's first line |

Format: first line `$ <command>`, optional second line `# exit: <code>`,
then the raw output.

`distill bench fixtures` measures them; the test suite fails if any
protected (error-like) line is missing from a distilled result.
`scripts/compare-rtk.sh fixtures` runs the same files through RTK (see
`docs/COMPARISON.md`).

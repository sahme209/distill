Fixtures are real command output captured on macOS, with home paths replaced
by /Users/dev. Two are hand-written in the shape of real tool output because
the npm registry was unreachable when they were recorded: npm-install.txt and
jest-fail.txt.

Format: first line `$ <command>`, optional second line `# exit: <code>`,
then the raw output.

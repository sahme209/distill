#!/bin/bash
# Reproduce the Distill-vs-RTK comparison in docs/COMPARISON.md.
#
#   scripts/compare-rtk.sh [FIXTURES_DIR] [OUT_DIR]
#
# For every fixture (first line `$ <command>`, optional `# exit: N`), ask RTK
# what its own hook would run (`rtk rewrite`), then run exactly that with
# stand-in programs on PATH that print the recorded output. This exercises
# RTK's real filter code on the same bytes Distill sees. Each stand-in logs
# the arguments RTK passed; when RTK adds its own flags (for example
# `pytest --tb=short -q` or `jest --json`), the recorded output no longer
# matches what that command would print, so the script marks the fixture as
# not comparable instead of scoring it.
#
# Finally `distill bench --compare` scores both with the same token
# estimator and the same error-line check.
set -u
FX=${1:-fixtures}
OUT=${2:-$(mktemp -d)}
FX=$(cd "$FX" && pwd)
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
command -v rtk >/dev/null || { echo "rtk not found on PATH" >&2; exit 1; }
: > "$OUT/argv.log"
SCORE="$OUT/comparable"
rm -rf "$SCORE"
mkdir -p "$SCORE"

for f in "$FX"/*.txt; do
  stem=$(basename "$f" .txt)
  cmd=$(head -1 "$f" | sed 's/^\$ //')
  exit_code=0
  skip=1
  if sed -n 2p "$f" | grep -q '^# exit: '; then
    exit_code=$(sed -n 2p "$f" | sed 's/# exit: //')
    skip=2
  fi
  body="$OUT/.body-$stem"
  tail -n +$((skip + 1)) "$f" > "$body"

  rw=$(rtk rewrite "$cmd" 2>/dev/null | head -1)
  if [ -z "$rw" ]; then
    # RTK leaves the command alone: the agent sees the raw output.
    cp "$body" "$OUT/$stem.txt"
    cp "$f" "$SCORE/"
    echo "$stem: not rewritten by RTK (raw output)" >> "$OUT/argv.log"
    continue
  fi

  bin=$(mktemp -d)
  for prog in cargo git ls find grep rg npm npx pnpm yarn pip pip3 uv python python3 jest vitest pytest make swift go; do
    cat > "$bin/$prog" <<STUB
#!/bin/bash
echo "\$(basename "\$0") \$*" >> "$OUT/.argv-$stem"
cat "$body"
exit $exit_code
STUB
    chmod +x "$bin/$prog"
  done
  : > "$OUT/.argv-$stem"
  (cd /tmp && PATH="$bin:/usr/bin:/bin:$(dirname "$(command -v rtk)")" eval "$rw" > "$OUT/$stem.txt" 2>&1)
  rm -rf "$bin"

  # Comparable only if RTK ran the command with the recorded arguments.
  ran=$(head -1 "$OUT/.argv-$stem" | sed 's/ *$//')
  want=$(echo "$cmd" | sed 's/^npx //; s/^python3* -m //')
  calls=$(wc -l < "$OUT/.argv-$stem" | tr -d ' ')
  if [ "$calls" = "1" ] && [ "$ran" = "$want" ]; then
    cp "$f" "$SCORE/"
    echo "$stem: rtk ran '$ran' (comparable)" >> "$OUT/argv.log"
  else
    echo "$stem: rtk ran '$(tr '\n' ';' < "$OUT/.argv-$stem")' instead of '$cmd' (NOT comparable: RTK changed the command)" >> "$OUT/argv.log"
  fi
done

cat "$OUT/argv.log"
echo
distill bench "$SCORE" --compare "$OUT" --label RTK

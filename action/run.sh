#!/usr/bin/env bash
# Runs every tape in $TAPES (one path or glob per line), annotates failures,
# and writes a job summary. Fails at the end if any tape failed.
#
# Bash 3.2 compatible: that is what macOS runners have.
set -uo pipefail

tapes=()
while IFS= read -r pattern; do
  # Trim surrounding whitespace.
  pattern="${pattern#"${pattern%%[![:space:]]*}"}"
  pattern="${pattern%"${pattern##*[![:space:]]}"}"
  [ -n "$pattern" ] || continue
  before=${#tapes[@]}
  # git expands ** everywhere, including where bash can't.
  while IFS= read -r -d '' file; do
    tapes+=("$file")
  done < <(git ls-files -z --cached --others --exclude-standard -- ":(glob)$pattern" 2>/dev/null)
  if [ "${#tapes[@]}" -eq "$before" ]; then
    if [ -f "$pattern" ]; then
      tapes+=("$pattern")
    else
      echo "::error::No tape matches $pattern"
      exit 1
    fi
  fi
done <<< "$TAPES"
if [ "${#tapes[@]}" -eq 0 ]; then
  echo "::error::No tapes given"
  exit 1
fi

report=$(mktemp)
summary=$(mktemp)
evidence=()
failures=0
printf '| Tape | Result | Time |\n| --- | --- | --- |\n' > "$summary"

for tape in "${tapes[@]}"; do
  echo "::group::$tape"
  # A path starting with "-" would read as a flag.
  case "$tape" in -*) tape="./$tape" ;; esac
  code=0
  vhs-rs run --json --timeout "$TIMEOUT" "$tape" > "$report" || code=$?
  jq -r '.artifacts[]? | "wrote \(.path)"' "$report"
  echo "::endgroup::"
  if [ "$code" -eq 0 ]; then
    echo "ok: $tape"
  else
    failures=$((failures + 1))
    jq -r --arg tape "$tape" '
      def esc: gsub("%"; "%25") | gsub("\r"; "%0D") | gsub("\n"; "%0A");
      def prop: esc | gsub(":"; "%3A") | gsub(","; "%2C");
      (.failure.command_index) as $i
      | ([.commands[]? | select(.index == $i)][0]) as $cmd
      | (if .errors then [.errors[] | {line, message}]
         else [{line: ($cmd.line // 1),
                message: (.failure.message
                  + (if $cmd.detail.screen_text then "\n\nScreen:\n" + ($cmd.detail.screen_text | sub("\\s+$"; "")) else "" end))}]
         end)[]
      | "::error file=\($tape | prop),line=\(.line)::\(.message | esc)"' "$report"
    while IFS= read -r file; do
      evidence+=("$PWD/$file")
    done < <(jq -r '.artifacts[]? | select(.kind | startswith("failure_")) | .path' "$report")
  fi
  jq -r --arg tape "$tape" '
    def cell: gsub("[\r\n]+"; " ") | gsub("\\|"; "\\|") | gsub("`"; "") | gsub("<"; "&lt;");
    "| `\($tape | cell)` | \(if .exit_code == 0 then "✅ passed"
      else "❌ " + (.failure.message // .status | cell) end) | \((.duration_ms // 0) / 100 | round / 10)s |"' \
    "$report" >> "$summary"
done

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  { echo "### vhs-rs"; echo; cat "$summary"; } >> "$GITHUB_STEP_SUMMARY"
fi
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  {
    echo "failures=$failures"
    if [ "${#evidence[@]}" -gt 0 ]; then
      delimiter="evidence_$RANDOM$RANDOM"
      echo "evidence<<$delimiter"
      printf '%s\n' "${evidence[@]}"
      echo "$delimiter"
    fi
  } >> "$GITHUB_OUTPUT"
fi
rm -f "$report" "$summary"
echo "$((${#tapes[@]} - failures)) of ${#tapes[@]} tapes passed"
[ "$failures" -eq 0 ]

#!/bin/bash
# Fails when a private value or pattern is in a file or in the Git history. It prints only names.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

# Values that match anywhere
values=()
# Values that match only as a whole word, such as a short user name
words=()

if [[ -n ${TWS_ACCOUNT:-} ]]; then
    bytes=$(printf '%s' "$TWS_ACCOUNT" | od -An -tu1 | tr -s ' \n' ' ' | sed 's/^ //; s/ $//; s/ /, /g')
    values+=("$TWS_ACCOUNT" "$bytes" "$(printf '%s' "$TWS_ACCOUNT" | od -An -tx1 | tr -d ' \n')")
else
    echo "TWS_ACCOUNT is not set: the account code is checked by pattern only." >&2
fi
for word in "${TWS_LOGIN:-}" "${USER:-}" "$(hostname)" "$(hostname -s)"; do
    # A default name, such as the user of a CI runner, identifies no one
    case $word in
        '' | Mac | localhost | root | runner) ;;
        *) words+=("$word") ;;
    esac
done
if [[ -n ${HOME:-} ]]; then values+=("$HOME"); fi
# Further values, one per line: names, addresses, balances, or positions
while IFS= read -r value; do
    if [[ -n $value ]]; then values+=("$value"); fi
done <<<"${PRIVATE_VALUES:-}"

# Split so that this script does not match itself
paths='/Us''ers/'
patterns="$paths|DU[0-9]+|[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+\.[A-Za-z]{2,}"
# A workflow names actions by version, and GitHub's own addresses identify no one
allowed='users\.noreply\.github\.com|uses: [^ ]+@[^ ]+|git@github\.com'

found() {
    local text=$1 value
    if grep -aqE -- "$patterns" < <(printf '%s' "$text" | sed -E "s#$allowed##g"); then return 0; fi
    for value in ${values[@]+"${values[@]}"}; do
        if grep -aqF -- "$value" <<<"$text"; then return 0; fi
    done
    for value in ${words[@]+"${words[@]}"}; do
        if grep -aqwF -- "$value" <<<"$text"; then return 0; fi
    done
    return 1
}

status=0
report() {
    echo "$1"
    status=1
}

while IFS= read -r file; do
    if [[ -f $file ]] && found "$file
$(cat -- "$file")"; then report "$file"; fi
done < <(git ls-files --cached --others --exclude-standard)

while IFS= read -r commit; do
    if found "$(git log -1 --format='%an <%ae>%n%cn <%ce>%n%B' "$commit")"; then
        report "commit $commit: author or message"
    fi
    while IFS= read -r file; do
        if found "$file
$(git show "$commit:$file")"; then report "commit $commit: $file"; fi
    done < <(git diff-tree --no-commit-id --name-only -r --root --diff-filter=AMR "$commit")
done < <(git rev-list --all)

if (( status == 0 )); then echo "No private value or pattern found."; fi
exit "$status"

#!/usr/bin/env bash
# Generate a changelog from the conventional commits between two git refs.
# Usage: gen-changelog.sh TAG [PREVIOUS_TAG]
# Without PREVIOUS_TAG, all commits up to TAG are listed.
set -euo pipefail

TAG="${1:-HEAD}"
PREV="${2:-}"

if [[ -n "${PREV}" ]]; then
    RANGE="${PREV}..${TAG}"
    echo "## Changes since ${PREV}"
else
    RANGE="${TAG}"
    echo "## Changes"
fi
echo ""

LOG="$(git log --no-merges --format='%h%x09%s' "${RANGE}" --)"

declare -A TITLE=(
    [feat]="Features" [fix]="Bug Fixes" [perf]="Performance" [refactor]="Refactoring"
    [test]="Tests" [docs]="Documentation" [ci]="CI/CD" [chore]="Chores" [build]="Build"
    [style]="Style" [revert]="Reverts" [other]="Others"
)
declare -A SECTION=()
PATTERN='^([a-z]+)(\(([^)]+)\))?(!)?: (.+)$'

while IFS=$'\t' read -r hash subject; do
    [[ -n "${hash}" ]] || continue
    type=other
    text="${subject}"
    if [[ "${subject}" =~ ${PATTERN} ]] && [[ -n "${TITLE[${BASH_REMATCH[1]}]:-}" ]]; then
        type="${BASH_REMATCH[1]}"
        text="${BASH_REMATCH[5]}"
        [[ -z "${BASH_REMATCH[4]}" ]] || text="BREAKING: ${text}"
        [[ -z "${BASH_REMATCH[3]}" ]] || text="**${BASH_REMATCH[3]}**: ${text}"
    fi
    SECTION[${type}]="${SECTION[${type}]:-}- ${text} (${hash})"$'\n'
done <<< "${LOG}"

if [[ ${#SECTION[@]} -eq 0 ]]; then
    echo "_No commits in this range._"
fi
for type in feat fix perf refactor test docs ci chore build style revert other; do
    [[ -n "${SECTION[${type}]:-}" ]] || continue
    printf '### %s\n\n%s\n' "${TITLE[${type}]}" "${SECTION[${type}]}"
done

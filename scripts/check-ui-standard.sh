#!/usr/bin/env bash
# Check that Slint app UI follows the Bread UI Standard through bread-ui.
# Usage: scripts/check-ui-standard.sh PATH...
set -euo pipefail

allow_file="${UI_STANDARD_ALLOWLIST:-$(dirname "$0")/ui-standard-allowlist.txt}"
status=0

allowed() {
    local path="$1"
    [ -f "$allow_file" ] || return 1
    while IFS='|' read -r prefix reason; do
        case "$prefix" in ''|'#'*) continue ;; esac
        # shellcheck disable=SC2053
        if [[ "$path" == $prefix ]]; then return 0; fi
    done < "$allow_file"
    return 1
}

check() {
    local root="$1" path="$2"
    if allowed "$path"; then return; fi
    local rel="${path#"$root"/}"
    local found
    found=$(grep -nE '^[[:space:]]*(export[[:space:]]+)?global[[:space:]]+(Theme|Icons|Motion|Curve|Navigation)[[:space:]]*\{' "$path" || true)
    if [ -n "$found" ]; then
        echo "$rel: local design-system global (use @bread-ui):"
        echo "$found" | head -3
        status=1
    fi
    found=$(grep -nE '^[[:space:]]*(export[[:space:]]+)?component[[:space:]]+(Glyph|Words|WrapWords|Note|WrapNote|Sub|Heading|Label|Press|Ring|Selectable|Button|PrimaryButton|DestructiveButton|ToolbarButton|IconButton|Field|Switch|Toggle|Surface|Card|Title|Notice|Choices|Scroller|Notes|Mono|Meter|ListLine|PictureCard|Badge|Keycap|MenuItem|Menu|Tabs|EmptyState|Slider|Slide|Row|Tile|Keys|Section|Graph|WidgetRows)[[:space:]]' "$path" || true)
    if [ -n "$found" ]; then
        echo "$rel: local copy of a bread-ui component:"
        echo "$found" | head -3
        status=1
    fi
    found=$(sed 's://.*::' "$path" | grep -nE '(^|[^A-Za-z0-9_])#[0-9a-fA-F]{3,8}([^A-Za-z0-9_]|$)|rgba?\(' || true)
    if [ -n "$found" ]; then
        echo "$rel: raw colour outside bread-ui (use Theme):"
        echo "$found" | head -3
        status=1
    fi
    found=$(sed 's://.*::' "$path" | grep -nE 'font-family:[[:space:]]*"' || true)
    if [ -n "$found" ]; then
        echo "$rel: literal font-family (use Theme.font / Theme.mono):"
        echo "$found" | head -3
        status=1
    fi
    found=$(sed 's://.*::' "$path" | grep -nE 'duration:[[:space:]]*[1-9][0-9]*(ms|s)' || true)
    if [ -n "$found" ]; then
        echo "$rel: literal animation duration (use Motion or Theme):"
        echo "$found" | head -3
        status=1
    fi
    found=""
    if grep -qE '(Glyph|VectorIcon)' "$path"; then
        cmd_hits=$(perl -0777 -ne 'while (/(?:Glyph|VectorIcon)\s*(?:\w+\s*)?\{[^{}]*?commands\s*:/sg) { my $pre=substr($_,0,$-[0]); my $line=($pre=~tr/\n//)+1; print "$line\n"; }' "$path" | sort -un | head -3 || true)
        [ -n "$cmd_hits" ] && found="${found}${cmd_hits}"
    fi
    if [ -n "$found" ]; then
        echo "$rel: direct icon drawing (use named Glyph/Icons):"
        echo "$found" | head -3
        status=1
    fi
}

if [ "$#" -eq 0 ]; then
    set -- .
fi

for root in "$@"; do
    [ -d "$root" ] || { echo "check-ui-standard: not a directory: $root" >&2; exit 2; }
    while IFS= read -r path; do
        case "$path" in
            */bread-ui/*|*/templates/*|*/target/*|*/node_modules/*) continue ;;
        esac
        check "$root" "$path"
    done < <(find "$root" -type f -name '*.slint' -not -path '*/target/*' -not -path '*/node_modules/*' | sort)
done

exit "$status"

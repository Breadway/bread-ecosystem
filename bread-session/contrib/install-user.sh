#!/usr/bin/env bash
set -euo pipefail
umask 077

# Installs a previously built binary. No runtime Python dependency.
binary=${1:?Usage: install-user.sh /path/to/bread-session [--no-activate]}
activate=${2:-}
[[ -x "$binary" ]] || { echo "Binary is not executable: $binary" >&2; exit 1; }
[[ -z "$activate" || "$activate" == --no-activate ]] || { echo "Unknown option: $activate" >&2; exit 1; }
command -v jq >/dev/null
config_dir="$HOME/.config/hypr"
binds="$config_dir/binds.json"
autostart="$config_dir/autostart.json"
destination="$HOME/.local/bin/bread-session"
state="${XDG_STATE_HOME:-$HOME/.local/state}/bread-session"
[[ -f "$binds" && -f "$autostart" ]] || { echo 'BOS binds.json and autostart.json must exist.' >&2; exit 1; }
jq -e '.bindings | type == "array"' "$binds" >/dev/null
jq -e '.extra | type == "array"' "$autostart" >/dev/null
quoted=$(jq -nr --arg path "$destination" '$path | @sh')
keep="$quoted keep"
show="$quoted show"
log_quoted=$(jq -nr --arg path "$state/watch.log" '$path | @sh')
watch="$quoted watch >> $log_quoted 2>&1"

# Preserve all unrelated bindings. Treat Ctrl and Control as the same modifier.
jq -e --arg keep "$keep" --arg show "$show" '
  .default_mods as $default |
  [.bindings[] | select((.key | ascii_upcase) == "H") |
   ((.mods // $default) | map(ascii_upcase | if . == "CONTROL" then "CTRL" else . end) | sort) as $mods |
   select(($mods == ["CTRL","SUPER"] and .command != $keep) or
          ($mods == ["CTRL","SHIFT","SUPER"] and .command != $show))] | length == 0
' "$binds" >/dev/null || { echo 'The proposed keep/show shortcuts are already in use.' >&2; exit 1; }

# Validate active bindings before changing persistent configuration.
if [[ "$activate" != --no-activate ]]; then
    hyprctl -j binds | jq -e --arg keep "$keep" --arg show "$show" '
      [.[] | select((.key | ascii_upcase) == "H") |
       select((.modmask == 68 and .arg != $keep and .description != "bread-session: keep") or
              (.modmask == 69 and .arg != $show and .description != "bread-session: show"))] | length == 0
    ' >/dev/null || { echo 'An active binding already uses the proposed shortcuts.' >&2; exit 1; }
fi

new_binds=$(mktemp "$config_dir/.bread-session-binds.XXXXXX")
new_autostart=$(mktemp "$config_dir/.bread-session-autostart.XXXXXX")
trap 'rm -f "$new_binds" "$new_autostart"' EXIT
jq --arg keep "$keep" --arg show "$show" '
  .bindings = ([.bindings[] | select(.command != $keep and .command != $show)] + [
    {action:"exec",category:"windows",mods:["SUPER","CTRL"],key:"H",command:$keep,label:"Keep and hide terminal",options:{description:"bread-session: keep"}},
    {action:"exec",category:"windows",mods:["SUPER","CTRL","SHIFT"],key:"H",command:$show,label:"Show a kept terminal",options:{description:"bread-session: show"}}
  ])
' "$binds" > "$new_binds"
jq --arg watch "$watch" '
  .extra = ([.extra[] | select(.label != "Kept terminal windows (bread-session)")] + [
    {command:$watch,label:"Kept terminal windows (bread-session)",enabled:true}
  ])
' "$autostart" > "$new_autostart"
stamp=$(date +%Y%m%d-%H%M%S-%N)
mkdir -p "$HOME/.local/bin" "$state"
chmod 700 "$state"
cp -p "$binds" "$binds.before-bread-session-$stamp"
cp -p "$autostart" "$autostart.before-bread-session-$stamp"
chmod 600 "$binds.before-bread-session-$stamp" "$autostart.before-bread-session-$stamp"
install -m 755 "$binary" "$destination.new"
mv "$destination.new" "$destination"
mv "$new_binds" "$binds"
mv "$new_autostart" "$autostart"

if [[ "$activate" != --no-activate ]]; then
    # Register only absent bindings; do not reload the compositor or move windows.
    for spec in '68|SUPER + CTRL + H|keep' '69|SUPER + CTRL + SHIFT + H|show'; do
        IFS='|' read -r mask keys verb <<< "$spec"
        if ! hyprctl -j binds | jq -e --argjson mask "$mask" '[.[] | select(.modmask == $mask and (.key | ascii_upcase) == "H")] | length > 0' >/dev/null; then
            command_lua=$(jq -nr --arg cmd "$quoted $verb" '$cmd | tojson')
            reply=$(hyprctl eval "hl.bind(\"$keys\",hl.dsp.exec_cmd($command_lua),{description=\"bread-session: $verb\"})")
            [[ "$reply" == ok ]] || { echo "$reply" >&2; exit 1; }
        fi
    done
    # Let the compositor own the watcher, independent of the installer shell.
    # Duplicate startup is harmless: the watcher holds an exclusive lock.
    watch_lua=$(jq -nr --arg cmd "$watch" '$cmd | tojson')
    reply=$(hyprctl eval "hl.dispatch(hl.dsp.exec_cmd($watch_lua))")
    [[ "$reply" == ok ]] || { echo "$reply" >&2; exit 1; }
fi
printf 'Installed %s\nKeep and hide: Super+Ctrl+H\nShow kept window: Super+Ctrl+Shift+H\n' "$destination"

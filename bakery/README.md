# bakery

Package manager for the bread ecosystem. Usage lives in the
[repo README](../README.md).

## Install prefix

Default root is `~/.local` (bins in `~/.local/bin`, data in
`~/.local/share`). That is the plain `get.sh` path (non-BOS installs) and
must stay the default.

BOS sets a system prefix so bakery-managed desktop apps live on the `@`
root subvolume and are included in snapper/grub-btrfs snapshots:

```toml
# /etc/bakery/config.toml
prefix = "/usr/local"
```

`BAKERY_PREFIX` overrides the config file. A non-home prefix installs:

| Thing | Path |
|-------|------|
| bins | `$prefix/bin` |
| share / desktop / licenses / data | `$prefix/share/...` |
| systemd user units | `/usr/lib/systemd/user` |

Per-user state (`installed.json` and pre-update backups) stays in
`~/.local/state/bakery`. Writes that need root use `sudo -n`, then
`pkexec`. `bakery doctor` prints the active prefix.

### Checking and recovering an installation

`bakery doctor` warns if PATH or an active user service selects a different
executable. Missing dependencies or binaries fail the check. `bakery verify`
returns nonzero for missing, changed or unverifiable binaries.

Bakery stages all package binaries before replacing any. A reported placement,
setup or state-save failure triggers restoration of the prior binaries. This
is per package and does not cover abrupt termination or external hook effects.
`bakery rollback NAME` exchanges the current and previous binary generations,
including their file lists and track. Units, config and application data are
not rolled back. Legacy backups require the same binary names. Preview with
`bakery --dry-run rollback NAME`.
Install and update previews read the signed cached index. Run `bakery list`
first if the selected track has no cached index.

`bakery clean` reports historical and removed-package backups in bytes.
`bakery clean --prune` deletes those candidates, preserving the rollback
target for each installed package. Mutations share a per-user operation lock.
GNU coreutils `timeout` bounds external service, archive and hook commands.

## Snapper package transactions

System-prefix installs can opt into a numbered pre/post pair around each
`install`, `update` (including `self-update`), `remove`, or `rollback` command:

```toml
# /etc/bakery/config.toml
prefix = "/usr/local"
snapper_configs = ["root", "home"]
```

Bakery creates a pre snapshot for each configured Snapper configuration and
closes it with a post snapshot referencing its number, including when a package
command fails after partial writes. The post description records the outcome.
Missing Snapper configurations or snapshot errors produce warnings and preserve
the package command's result. A forced kill or failed post snapshot can still
leave a pre snapshot, so inspect warnings and Snapper's cleanup policy.

Snapshot commands run directly, then try non-interactive `sudo -n` when needed.
Grant Snapper access with its `ALLOW_USERS` setting or a suitably restricted
sudo rule. Bakery never requests an interactive password for snapshots.
User-prefix installs, read-only commands, and `--dry-run` create no snapshots.
Commands that find no changes may create an empty pair. `--no-hooks` disables
package `post_install` scripts, not transaction snapshots. `bakery capabilities`
reports `snapper-transactions-v1` for support and
`snapper-transactions-configured-v1` when this invocation uses an opted-in
system prefix. Update wrappers should check the configured token under the
same privilege context as the update to avoid duplicate pairs.

### Login tools (breadlock and breadgreet)

`bakery install breadlock` (or `breadgreet`) and `bakery update breadlock` run
pacman for the `breadlock` package, which ships both tools and the PAM files.
Bakery records nothing for them, does not refresh pacman's databases, and leaves
removal and rollback to pacman. `bakery update --all` does not include them.

The repository follows `bakery track`: `breadway`, `breadway-beta` or
`breadway-dev`. After moving to a calmer track, `bakery update breadlock` offers
the older package and pacman asks before downgrading.

Test tracks are signed with their own key and need setting up once. Only do this
on a machine where you want test builds, and keep these sections below
`[breadway]` so `pacman -Syu` stays on stable:

```sh
curl -fsS https://dl.breadway.dev/breadway-test-repo.asc | sudo pacman-key --add -
sudo pacman-key --lsign-key 784821D1E0558F0195C55E3354897ACC6428255C
```

```ini
[breadway-beta]
SigLevel = Required
Server = https://dl.breadway.dev/arch-beta/$arch

[breadway-dev]
SigLevel = Required
Server = https://dl.breadway.dev/arch-dev/$arch
```

A broken test build of a locker or greeter can stop you unlocking or logging in.
Keep a TTY login working and the last stable package in pacman's cache.

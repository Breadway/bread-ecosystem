# Third-party components

## Slint

`bread-auth` uses Slint under the Slint Royalty-free Licence 2.0. Attribution
is provided with the `AboutSlint` widget in the About card, toggled by the
About button in the header. The licence is at https://slint.dev/royalty-free.

## Nested MCP servers

The MCP servers under `mcps/` keep their own licence files. Those files and
the licence headers in the nested projects remain authoritative and are not
changed by this repository's MIT licence. In particular the GPL and AGPL
MCP servers under `mcps/` stay under their existing licences.

## Crates and packages

Rust crates are pinned in `Cargo.lock` under MIT, Apache-2.0, BSD and similar
permissive licences. JavaScript packages under `mcps/` are pinned in their
own lockfiles. Release third-party notices are generated for release
artifacts.

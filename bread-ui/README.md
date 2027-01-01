# bread-ui

Shared Slint UI library for the Bread Ecosystem. It is the single home for the
Bread UI Standard (v2) tokens, icons, motion and shared primitives, plus the
shared Rust palette/theme helpers (`bread_ui::look`).

## Slint side

Point `slint-build` at the crate with library paths from the Cargo build
metadata:

```rust
fn main() {
    let ui = std::env::var("DEP_BREAD_UI_UI_PATH").expect("bread-ui build metadata");
    let config = slint_build::CompilerConfiguration::new()
        .with_library_paths([("bread-ui".into(), ui.into())].into_iter().collect());
    slint_build::compile_with_config("ui/app.slint", config).unwrap();
}
```

Then import from the public names instead of keeping local copies:

```slint
import { Theme } from "@bread-ui/theme.slint";
import { Icons } from "@bread-ui/icons.slint";
import { Motion, Curve } from "@bread-ui/motion.slint";
import { Button, Field, Glyph, Words, Card, Toggle } from "@bread-ui/parts.slint";
```

Files:

- `ui/theme.slint`: `Theme` global (Knead tokens and defaults, compatibility
  tokens for bos-settings while it migrates).
- `ui/icons.slint`: `Icons.named(name)` union of every app's icons.
- `ui/motion.slint`: `Motion` and `Curve` timing globals.
- `ui/parts.slint`: shared components used across apps.

New standard elements are exported from `@bread-ui/parts.slint`: PrimaryButton, DestructiveButton, ToolbarButton, Slider, ListLine, PictureCard, Badge, Keycap, Menu, MenuItem, Tabs, EmptyState.

## Rust side

`bread_ui::look` holds the shared palette parsing, contrast, colour mixing,
timing and Knead socket/wallpaper following code:

```rust
bread_ui::apply_knead!(window.global::<Theme>(), all);
bread_ui::apply_wallpaper!(window.global::<Theme>(), all);
let _timer = bread_ui::follow!(
    move |all| { /* upgrade + apply Knead */ },
    move |all| { /* apply wallpaper */ },
);
```

See `~/Projects/Websites/bread-design-standard/standard/bread-ui-standard.md`
for the standard itself.
## Standard coverage

`@bread-ui/bread-ui.slint` is the single import for Theme, Icons, Motion and
every component in the Bread UI Standard: Button, PrimaryButton,
DestructiveButton, ToolbarButton, IconButton, Field, Switch, Toggle, Row,
ListLine, Tile, Slider/Slide, Card, PictureCard, Badge, Keycap, Meter,
Menu/MenuItem, Title, Section, EmptyState and Tabs.

New apps can start from `templates/slint-app` and use
`bread_ui::theme_app!`. `scripts/check-ui-standard.sh` lints app UI against the
standard; existing exceptions live in `scripts/ui-standard-allowlist.txt`.

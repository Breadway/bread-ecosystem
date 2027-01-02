//! Shared Slint UI library for Bread apps.
//!
//! The `ui` directory is the Slint library imported as `@bread-ui/...`.
//! `look` carries the shared palette, contrast, timing and Knead settings
//! code so apps do not each reimplement it.
#![forbid(unsafe_code)]

pub use serde_json;

pub mod look;

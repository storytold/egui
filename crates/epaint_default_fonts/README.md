# `epaint_default_fonts` -  fonts for epaint and egui

[![Latest version](https://img.shields.io/crates/v/epaint_default_fonts.svg)](https://crates.io/crates/epaint_default_fonts)
[![Documentation](https://docs.rs/epaint_default_fonts/badge.svg)](https://docs.rs/epaint_default_fonts)
[![unsafe forbidden](https://img.shields.io/badge/unsafe-forbidden-success.svg)](https://github.com/rust-secure-code/safety-dance/)
![MIT](https://img.shields.io/badge/license-MIT-blue.svg)
![Apache](https://img.shields.io/badge/license-Apache-blue.svg)

Default fonts that are used in `epaint` and `egui`. Not intended for use as a standalone library.

Made for [`egui`](https://github.com/emilk/egui/).

The default font definitions use byte accessors that preserve static font loading on native
targets. In browser builds they store the same bundled fonts compressed with Brotli and decode
each font once on first use. All glyphs and font bytes are retained; existing public raw-byte
constants remain available. Tests compare decompressed data with each original font file.

Consumers that build their own font definitions can use `hack_regular()`, `ubuntu_light()`,
`egui_icons()`, and the feature-gated `noto_emoji_regular()` and `emoji_icon()` accessors to
benefit from browser compression. Referencing a raw-byte constant directly still embeds its
uncompressed font. The existing font license files must accompany redistributed font data.

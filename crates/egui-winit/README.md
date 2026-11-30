# egui-winit

[![Latest version](https://img.shields.io/crates/v/egui-winit.svg)](https://crates.io/crates/egui-winit)
[![Documentation](https://docs.rs/egui-winit/badge.svg)](https://docs.rs/egui-winit)
![MIT](https://img.shields.io/badge/license-MIT-blue.svg)
![Apache](https://img.shields.io/badge/license-Apache-blue.svg)

This crates provides bindings between [`egui`](https://github.com/emilk/egui) and [`winit`](https://crates.io/crates/winit).

The library translates winit events to egui, handled copy/paste, updates the cursor, open links clicked in egui, etc.

## Identified clipboard requests

Applications that implement their own paste commands can send
`ViewportCommand::RequestPasteWithId(id)` or call `State::request_paste_with_id`.
Each request receives one `Event::PasteCompleted` with that identifier and a
`ClipboardPasteResult`: text, image, empty, failed, or cancelled. Identifiers must
be unique among the viewport's pending requests. Destroying the viewport drops
its undelivered input.

These responses are not also ordinary `Paste`/`PasteImage` events. A later
keyboard paste never inherits a menu request's policy, even if the original
Wayland transfer is still pending. Input, focus and window invalidation retire
identified transfers explicitly; the existing bounded transfer/decode budgets
remain unchanged.

Both native eframe backends support this command. Existing `RequestPaste` and
keyboard callers keep their ordinary event contract. Browser DOM paste dispatch
is unchanged: programmatic viewport paste commands remain unsupported by the web
backend, and this API does not add browser clipboard permissions or reads.

The opt-in `clipboard_image_probe` example accepts `p` to request an identified
paste and logs its terminal response separately from Ctrl+V.

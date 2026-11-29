An app whose root window is never shown: every window is an immediate child viewport of it
(`NativeOptions::never_show_root`). Each child can be closed on its own; closing the last one ends the app.

```sh
cargo run -p never_shown_root
```

`GLOW=1` selects the glow renderer, `ANIMATE=1` makes the windows repaint continuously, `NEVER_SHOW_ROOT=0` shows the root too.

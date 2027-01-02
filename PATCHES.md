# Craft suite patches on egui 0.37.0 (`craft/0.37`)

Base: upstream tag `0.37.0` (`841a328b`). Each patch is a `craft/<topic>` branch off `0.37.0` (or off the
topic named in its row), merged here in table order. The workspace patches `winit` to aiongg/winit
`craft/0.30.13-lang` (storytold/winit `craft/0.30.13` plus W17–W27). Apps patch every egui-workspace crate they use to this checkout, so only one egui resolves.
Drop a patch when an egui release in use contains it.

| # | Commit | Crate | Change | Upstream | Source in the suite |
|---|---|---|---|---|---|
| E1 | `8f3abf06` | eframe | `NativeOptions::viewport_hooks` (`ViewportHooks`): each viewport's native window on create/remove, and every viewport's raw input before egui (immediate viewports included); honoured by `run_native` and `create_native` | not proposed upstream yet | craft-tablet (native Wayland pen input) |
| E2+E3 | `9dd799ab` | egui-wgpu | fit a surface within `max_texture_dimension_2d`; first configure and renderer creation inside wgpu error scopes, returned as `WgpuError::ConfigureSurface` / `CreateRenderer` | not proposed; the surface fit would close emilk/egui#8361 | pdfcraft#609 (#577), #617 (#519), #1042; gridcraft#761 |
| E4 | `66bacf23` | egui-winit | Wayland: copy and paste through winit's clipboard (`winit::platform::wayland::Clipboard`, W15), so smithay-clipboard doesn't bind a second data device; PRIMARY goes through arboard meanwhile | emilk/egui#8657 (draft) | photocraft#7828, filmcraft#1115, pdfcraft#3254 (Hyprland); storytold/egui `craft/0.36.2` `c01acc2`; needs winit W15 |
| E5 | `0e27d87e`, `777977b7`, `f7e89e23`, `5b2b8e19` | epaint, egui | bidi text: right-to-left runs shaped, rows in visual order, marks, end caret and selection; word-motion underflow fix; tests build without `default_fonts` | emilk/egui#8577 (open) ported, with #8698 and review fixes | language support (craft-libs#198) |
| E6 | `0abfabcf` | egui | `request_focus` on the focused widget no longer interrupts IME composition | not proposed | IME input |
| E7 | `0670c58a` | egui-winit | Windows: letter keys from the virtual-key code on layouts without A–Z (Russian, Arabic, Hebrew) | not proposed | shortcuts on non-Latin layouts |
| E8 | `1b03c10f` | egui | `TextEdit` no longer clips glyphs above or below the row (Thai, Vietnamese, Arabic marks) | not proposed | language support |
| E9 | `b2f5cafc`, `e1341a3d`, `5105330d`, `75a5b3d3` | egui | `Style::right_to_left` mirrors menus, scroll bars, headers, title bars, combo boxes, checkboxes, popups, resize grips | not proposed | RTL UI (craft-libs#198) |
| E10 | `dc90c13e`, `c8e573f7`, `34b2c0d4` | eframe (web) | named keys not typed as text; letter keys from `KeyboardEvent.code` on non-Latin layouts; `lang` on the hidden input and speech | not proposed | web builds |
| E11 | `92e61afd` | epaint | glyphs rasterized on a single-threaded vello_cpu context, so its `multithreading` feature no longer panics | emilk/egui#8641 (open draft, flush only) | servo and VectorCraft enable `multithreading` |
| E12 | `e955bb18`, `485c0b89`, `0185887c`, `7015ac23`, `4067b2c4`, `620e070e` | epaint, egui | `LayoutJob::direction`; RTL paragraphs right-aligned; `…` at the visual end; UAX #9 rule L1; linear-time reordering in which isolate initiators, PDI and marks like RLM keep their own levels (on E5) | not proposed; follow-up to #8577 | language support |
| E13 | `5e4da7f4` | epaint, egui | caret, hit-test, Delete and Backspace by grapheme cluster (on E5) | not proposed | language support |
| E14 | `cbd77549`, `b3722ac0` | epaint, egui | `FontTweak::fallback_align`: fallback fonts on the primary baseline, rows grow to fit; default unchanged | not proposed | CJK and Indic fallback fonts |
| E15 | `f1cae609` | epaint, egui | `LineBreaker` trait (`SimpleLineBreaker` keeps the old rules), grapheme-safe emergency breaks, `LayoutJob::language` | not proposed | craft-text line breaking |
| E16 | `b3ef9771`, `bed6dfe3` | epaint, egui | visual cursor movement with affinity, Home/End in reading order, password mask per cluster, neutral paragraphs inherit direction | not proposed | language support |
| E17 | `520435df` | egui | `Context::set_language`, `UiBuilder::language`, `Response::accessible_language`; AccessKit root language; one text run per bidi level | not proposed | screen readers (craft-libs#198) |
| E18 | `89de8f3c` | eframe | `Frame::set_ui_language` sets `Context::set_language`; web falls back to `Context::language` | fork-only | craft-i18n UI language |
| E19 | `d64047bf`, `642b74f7`, `baeb4515` | egui-winit, egui | one letter-key rule for Windows, macOS and Linux (first Latin group); `RawInput::keyboard_layout_is_latin`; `RawInput::latin_layout_chars` (each key's Latin layout character, so a key without a Latin letter is no letter shortcut) | fork-only until winit has the APIs | shortcuts on non-Latin layouts; needs winit `craft/0.30.13-lang` |
| E20 | `23955535` | egui | widget text laid out in the language of its `Ui` | fork-only (goes with E15 and E17) | language support |
| E21 | `a70470b0` | egui-winit, egui | `ImeEvent::DeleteSurroundingBytes`: `TextEdit` deletes the exact bytes an input method replaces, in the commit's undo step | not proposed | macOS press-and-hold and dictation, Wayland input methods; needs winit `craft/0.30.13-lang` |
| E22 | on `craft/interact-enabled` | egui | `TextEditState::preedit`: the IME composition's pre-edit range and text, so a widget wrapping `TextEdit` can tell marked text from committed text; a new IME context (focus gained, the editor back after a pass without it, a purpose change) ends the old composition, its pre-edit text kept as typed | not proposed | craft-ui text fields (`behavior::Typing`) |
| E23 | on `craft/interact-enabled` | egui | `Response::describe_for_accessibility` is public: the AccessKit description and name `on_hover_text` sets, for tooltips with other contents | upstreamable | craft-ui `TooltipExt` |
| E24 | on `craft/interact-enabled` | egui | `ScrollArea::horizontal_scroll_bar_label` and `vertical_scroll_bar_label`: the AccessKit name of each scroll bar (WCAG 4.1.2); no name by default | upstreamable | craft-libs `List` accessibility check |
| E25 | on `craft/interact-enabled` | egui | `Context::set_accesskit_focus`: reports a widget as the AccessKit focus for one pass without changing `memory.focused()` or event routing, for menus that light a row while no widget has egui focus | upstreamable | craft-libs `Menu` |
| E26 | on `craft/interact-enabled` | egui | a pointer press goes to the widget under the press position (`PointerEvent::Pressed::position`), not the one under the pass's last pointer position: when a press and moves arrive in one pass (a quick drag, a slow frame), `begin_pass` hit-tests the press at its own position, so `is_pointer_button_down_on`, `drag_started` and `clicked` name the widget `PointerState::press_origin` is over; hover stays at the last position | upstreamable | craft-ui `Rulers` (corner and ruler strips next to the canvas) |
| E27 | on `craft/interact-enabled` | egui | `DragAndDrop::aborted_by_escape`: true in the pass where Escape cleared the payload, so a widget that owns a drag can tell an Escape cancel from `clear_payload` or another widget's `set_payload` | upstreamable | craft-libs `List` reorder drag |
| E28 | on `craft/framework-patches` | egui | `Context::set_layer_order(&[LayerId])`: layers the caller lists end each pass above every unlisted layer of the same `Order`, in list order, each with its unlisted sublayers directly above it, after egui's own sort and sublayer splice; `move_to_top` and `Area` raise-on-press then reorder only unlisted layers; `order_map`, `compare_order` and the modal gate follow the final order | upstreamable | craft-ui overlay layer order |
| E29 | on `craft/framework-patches` | egui | `Context::register_accesskit_parent` is public: a member with no egui widget registers its id and its parent `Ui`'s unique id before it creates its node | upstreamable | craft-ui arena members |
| E30 | on `craft/kittest-input-hook` | egui_kittest | the eframe harness (`HarnessBuilder::build_eframe`) runs `App::raw_input_hook` on each pass's input before the pass, as eframe does every frame, so an app's before-input work runs in its tests; the `Ui` harnesses are unchanged | upstreamable | craft-ui `embed::before_input` in an app's `raw_input_hook` (PhotoCraft) |
| E31 | on `craft/focus-surrender` | egui | `Memory::set_focus_surrender(id, SurrenderFocusOn)`: the focused widget's own rule for a press or click elsewhere, in place of `InputOptions::surrender_focus_on`, while it keeps focus; egui's click-away reads it first | upstreamable | craft-ui: the runtime's focus moves only by its press rule, the app's own widgets keep egui's rule with the app's option |
| E32 | on `craft/ime-reset-retired` (off `craft/focus-surrender`) | egui, egui-winit, eframe | `Event::ImeResetRetired { request_id }`: an integration reports a reset request it dropped or could not complete (`PlatformOutput::retired_ime_resets`, eframe web's failed local reset), so a custom editor waiting for the completion asks again | upstreamable | craft-ui: the IME engine re-asks on the event instead of inferring a drop |
| E33 | on `craft/system-theme-event` (off `craft/ime-reset-retired`) | egui, egui-winit, eframe | `Event::SystemTheme(Theme)`: the integration reports the OS's light or dark preference as an event when it first knows it and on each change (egui-winit at `State::new` and on `WindowEvent::ThemeChanged`, eframe web at start and on the `prefers-color-scheme` change), beside `RawInput::system_theme` | upstreamable | craft-ui: the runtime's OS appearance reader takes the mode from the event and raises its generation on a change, with no per-frame compare |
| E34 | on `craft/popup-above-parent` (off `craft/system-theme-event`) | egui | a `Popup` (not a tooltip) makes its area a sublayer of the layer it opened from when both share an `Order`, so it stays directly above that layer; sublayers nest (each layer ends followed by its whole sublayer tree), and a layer listed in `set_layer_order` moves with its whole unlisted sublayer tree. An egui popup now sits under a later Foreground area that overlaps its parent, where it used to come to the top; this is intended | upstreamable | craft-ui: an app's egui popups (ComboBox, menus) stay above the dialog they opened from when the runtime stacks that dialog |
| E35 | on `craft/widget-rect-last-pass` (off `craft/popup-above-parent`) | egui | `Context::widget_rect_last_pass(id)` returns the `WidgetRect` a widget registered in the current viewport's last finished pass (beside `interactive_rects_last_pass`); `read_response` prefers the running pass, so between frames it answers the pass before last | upstreamable | craft-ui: automation bounds between frames answer the last finished pass, and `None` for a widget no longer shown |
| E36 | `3f56db2d` on `craft/pass-records` | egui | `Context::pass_mark`, `pass_records_since` and `replay_pass_records`: the shapes, widget rects and AccessKit nodes and parents one part of a pass added (`PassRecords`), which a later pass adds again in place of running that part | fork-only | craft-ui: run records of settled regions and memoized views |
| E37 | `e9711ca9` on `craft/kittest-with-context` | egui_kittest | `HarnessBuilder::with_context` runs the harness on a given `Context` instead of a new one, so state built before the harness that reads its own context (an app) shares memory, input and pass records with it | upstreamable | craft-ui test kit (app harnesses) |
| E38 | on `craft/pass-records-compare` (off `craft/pass-records`) | egui | `PassRecords::first_difference` compares two pass records (shapes layer by layer, widget rects, AccessKit nodes and parents) and names the first difference (`PassRecordsDiff`: kind, index, both records); a paint callback cannot be compared and is a difference of its own; `pass_records_since` gives shapes and widget rects with their layers sorted by order and id | fork-only (goes with E36) | craft-ui: the replay audit compares a memoized view's real run with its replay |
| E39 | on `craft/replay-offset` (off `craft/pass-records-compare`) | egui | `replay_pass_records` takes a `RecordShift` (offset in layer space, the clip the part ran under and the clip it is added under): shapes, widget rects and AccessKit bounds move by the offset, clip rects set inside the part move with it and are cut by the new clip, the part's outer clip becomes the new clip; `PassRecords::paints_callback` says whether records hold a paint callback, which a replay adds only where it was made | fork-only (goes with E36) | craft-ui: a memoized view whose room moved (a scroll) replays its record at the new place |
| E40 | on `craft/replay-offset` (after E39) | egui | a visible `Ui`'s registration of a widget that only invisible (sizing-pass) `Ui`s registered so far replaces that widget rect and takes its place at the top of its layer; `pass_records_since` finds widget rects by when they took their place (a per-entry placement count), so a part holds the widgets a sizing pass registered first; it leaves out `Shape::Noop` shapes and widgets neither visible nor enabled; `PassRecords::shifted`; `Ui::new` disables before it registers its widget, as `new_child` does | fork-only (goes with E36) | craft-ui: a memoized view's record holds what its run placed after a measuring sweep of the same ids; the replay audit compares a moved replay |
| E41 | on `accesskit-every-viewport` | eframe | every window eframe creates gets its own AccessKit adapter (wgpu and glow), created hidden and shown after the viewport's first paint unless its builder asks for hidden; AccessKit stays enabled while any window's adapter is active (`AccessKitActivation`), so one window deactivating no longer turns it off for the others; glow attaches a new adapter when a window is recreated with its `State` kept (Android resume) | not proposed; builds on storytold/egui#29 | screen readers in floating panels (immediate viewports) |
| E42 | on `ime-pending-reset` | egui | `Memory::focus_candidates`: the widgets interested in focus in the running viewport's pass, in the order they first registered (egui's Tab order), each with its layer and whether it is a text edit (`TextEdit` marks itself, `Memory::mark_text_candidate`); `Memory::focus_lock_filter`: the focused widget's event filter | fork-only | craft-ui: every focusable egui widget an app draws is a stop of the framework's one Tab order; an app widget whose filter keeps Tab keeps it |
| E44 | `fix/windows-tool-window` | egui, egui-winit | `ViewportBuilder::with_tool_window`: a Windows tool window, with no taskbar or Alt-Tab entry; the window is recreated on Windows only when the effective tool-window style changes, other platforms ignore it. egui-winit calls winit's `with_tool_window` on every Windows build, so a consumer that takes this patch also moves its own `[patch.crates-io]` winit to storytold/winit `2aa8330c` or later; `82db9597` or later also keeps a tool window off the taskbar after `set_skip_taskbar(false)` | not proposed | floating panels that stay out of the taskbar; needs storytold/winit `82db9597` |
| E45 | on `craft/rtl-menu-items-next` | egui | `Style::right_to_left` also right-aligns menu items: `Popup::menu` (so context menus, `MenuButton`, combo box lists and the color picker) and submenus lay out with `top_down_justified(Align::Max)` instead of `Align::Min`, still measured from the left so they stay as wide as their content; `Button::shortcut_text` goes to the left, while `left_text` and `right_text` keep their sides; left-to-right unchanged (on E9) | not proposed (upstream has no `right_to_left`) | RTL UI (craft-libs#198): every app's menus in Arabic, Hebrew and other right-to-left languages |

E1 changes from `e7e37ad`: the hooks are installed in `init_native`, so `create_native` uses them too, and a
unit test covers installing and replacing them. E2+E3 is the same change as `b02321d` with a `surface_fit`
test. E4 is storytold/egui `c01acc2` on 0.37's `unsafe` `Clipboard::new`; it is merged last because it
needs the `craft/0.30.13-lang` pin. The local E4/P2b follow-up below replaces E4's temporary
PRIMARY gap once the reviewed winit W15P API is pinned.

## Local migration follow-ups (not yet committed)

### Local E4/P2b: bounded asynchronous Wayland clipboard and PRIMARY bridge

Historical text-only boundary: the PNG integration status below supersedes its temporary
image refusal and pending-test statements.

`egui-winit` now consumes winit's reviewed W15/W15P transfer API for the Wayland event path
instead of calling the bounded-but-blocking `load_text`/`load_primary_text` compatibility
wrappers. A paste shortcut or middle-click starts `begin_load_text`/`begin_load_primary_text`
with a caller-owned `TransferHandle`; the transfer deadline and byte cap stay in winit, and the
worker only requests a repaint of the requesting viewport through `Context::request_repaint_of`.
The completion wake is not a generic `WindowEvent` broadcast and workers never inspect egui
state.

Each per-window `State` keeps the handle with its exact `ViewportId`, `WindowId`, focus owner
and input generation. The next `take_egui_input` drains a completed handle once, revalidates it
and emits `Event::Paste` or `Event::MiddleClickPaste`. A completion is dropped when the target
window was replaced or closed, the input generation moved on, a regular paste's focused widget
changed, or a middle-click's captured position resolves to a different egui layer (for example a
modal or popup). Another key press/edit, pointer press, focus loss, close or hide cancels the
handle. A wheel scroll cancels only a pending PRIMARY read. Key/pointer releases and repaints do
not cancel. A focus gain does not cancel a PRIMARY read from the same generation: a click-to-focus
compositor may dispatch the middle-click press before `wl_keyboard.enter`, so that `Focused(true)`
is part of the click. If winit rejects the PRIMARY read because the active seat has not focused
the window yet, the bridge keeps one deferred request and retries it when `Focused(true)` arrives.
A middle-click paste tolerates at most that one focus move; later focus churn is stale. This
preserves the old synchronous path's independence from keyboard focus without allowing a modal
opened later to receive the paste.

`PRIMARY` ownership claims and regular clipboard copy claims stay synchronous. `State` captures
winit's `InputOriginToken` while handling the triggering key press or pointer press/release and
consumes it for the next matching claim in the same generation, rather than reading the latest
serial at platform-output time. Programmatic output without a captured token falls back to winit's
latest fresh input origin; that provenance is approximate and documented here. A rejected claim
is logged at `warn` (instead of `debug`), counted by `State::clipboard_failure_count()`, leaves the
previous selection in place and is not retried. Winit permits one claim per selection family per
input turn, so a second same-pass `CopyText`/selection claim fails visibly under that contract.
`ViewportCommand::RequestPaste`, `RequestCopy` and `RequestCut` are routed through
`State::request_paste`, `request_copy` and `request_cut`; eframe no longer calls the blocking
`clipboard_text()`/`clipboard_image()` compatibility methods for those actions.

A present zero-byte regular or PRIMARY text stream is a successful empty value, not an absent
offer. Wayland image fallback is deliberately disabled on the event path until winit can carry an
image offer through a validated bounded transfer: there is no synchronous arboard read and no
arbitrary first-seat fallback there. An absent or non-text regular offer (including `InvalidData`,
which winit also uses for a stale winit self-source) and an image-only clipboard therefore become
a logged, counted no-op instead of a blocking image paste. Non-Wayland synchronous paths keep
their existing image fallback, and `get_image`/`set_image` remain arboard-only compatibility APIs
outside the event path. File-drop behavior is unchanged. A winit image-transfer API (or a
bounded image probe) and a distinct "non-text offer"/"stale self-source" error kind remain the
proper upstream follow-up; this fork does not modify winit. The focus owner used for revalidation
is egui's `Context`-global `Memory::focused`, so multiple viewports share that discriminator; the
per-state viewport, target window and input generation still prevent cross-window delivery.

Headless tests in `clipboard_bridge.rs` exercise delayed regular/PRIMARY completion and wake,
two independent targets, edit-generation/focus staleness, close and target replacement,
release/repaint non-cancellation, present-empty versus absent versus interrupted results,
synchronous once-per-family claims, exactly-once delivery, focus-gain survival, the single
middle-click focus-move tolerance, wheel/layer invalidation, deferred PRIMARY retry and captured
claim-token provenance. The production adapter is compiled only when winit provides the reviewed
W15P bounded API. These tests have not been run after this repair, and no compositor or native
Wayland evidence is claimed here: Hyprland, KWin and Mutter still need their matrix runs after the
winit and egui integration pins exist.

- Selection actions (#8763): response inspection no longer surrenders text focus. The
  click-away policy is applied when the widget is registered, inside its existing context
  lock. With `SurrenderFocusOn::Clicks`, same-pass toolbar actions can read the prior
  selection in either widget order. `Presses` still ends focus on press; an action delayed
  until release must capture its selection at press. Delayed context-menu actions own
  the selection captured when opened. Existing keyboard Copy and right-click caret
  placement are preserved. This does not extend unfocused selection lifetime.
  `crates/egui/tests/text_edit_selection_actions.rs` exercises real pointer and keyboard
  events: the three original regressions fail before the patch while both behavior controls
  pass. Eight tests now also cover restoring focus after toolbar actions, capture on press,
  and a discarded pass. The integrated egui suite passed 148 tests with clippy clean
  before the subsequent ScrollArea expansion; completion-popup tests passed all ten cases.

### Local P7: pair shortcut releases with delivered presses

`egui-winit` now remembers the actual egui key emitted for each physical/native key. Repeats retain that identity across layout or Command changes; release clears it only after the final physical alias releases. Clipboard interception retires a prior ordinary press and records that no replacement Key-down was sent. Windows IME interception retires the exact prior identity. Focus loss and viewport destruction clear tracking. Fully unidentified keys cannot be paired reliably after layout changes, so an unidentified release conservatively clears only that ambiguous subset; identified native scan codes retain normal pairing. Text and modifier reporting still uses the current OS event.

Fresh adversarial review identified clipboard-marker upgrades and defensive Process-release handling. Both are repaired. Fifteen X11-feature tests pass in `held-review-04`, including real State press/release helpers feeding egui key-down and press-count state; clippy passes in `held-lints-05`. The pinned Windows backend filters Process presses before this layer, so that branch is defensive compatibility. Default-feature/Wayland and native Windows/macOS delivery remain unqualified.

Selection follow-up review: delayed context-menu actions must capture the range when the menu opens; egui does not preserve an unfocused TextEdit range. Immediate `request_focus` before the field is shown can still be undone by its click-away policy. Toolbar actions that restore editing must apply their focus request after all relevant widgets have been shown (for example, collect the action and restore focus at the end of the UI closure). `request_focus_next_frame` is private to egui. The pointer-event condition now short-circuits before the per-widget focus lookup on idle passes. Completion-popup tests pass all ten cases. Five alternating baseline/patched idle-pass pairs completed with identical mesh hashes, but the timing coefficient of variation (5.45%/11.24%) exceeded the 5% noise gate. Performance qualification remains open; no speedup or equivalence is claimed.

### Local ScrollArea explicit-offset repair (qualification in progress)

A document zoom can request an offset beyond the previous frame's scroll bounds while also growing the content. The 0.37 beginning-of-pass kinetic step applied those old bounds to that new position: the content was painted at the requested offset, but the saved state sprung backward, moving it on the following frame. A programmatic offset also inherited an earlier gesture's velocity/animated target.

Explicit offsets now clear the previous velocity and target on the specified axes and skip the pre-layout physics step on those axes. End-of-pass clamping uses current content bounds. Other axes retain momentum. The managed `scroll-control-01` run demonstrated two failures before the repair (1800→1787.6 and 800→816.4). `scroll-fixed-01` passed the original seven tests, and WordCraft's pointer-zoom test passed in `targeted-08`. Fresh review found sticky-end and drag-release interactions; the expanded implementation clears those prior states per requested axis while preserving same-frame wheel and scroll-to actions. Sixteen ScrollArea tests and clippy pass in `scroll-review-03`. Tests drive actual drag press/move/release frames, priming the hit-test area before the press. The existing one-frame paint/state mismatch for out-of-range requests remains documented and is not claimed fixed.

### Local P7b: outgoing IME surrounding text and viewport-command ownership

`IMEOutput` now carries an IME-owning editor identity (`owner`), a per-focus
`context_generation`, the `IMEPurpose`, a bounded available/unavailable surrounding-text
payload and an `ImeChangeCause`; password contexts never publish text. `TextEdit` emits logical
committed text with UTF-8 byte cursor/anchor positions and excludes its pre-edit. `egui-winit`
delivers fresh text on Wayland through winit `text-input-v3`, using one dedicated clear for an
owner/generation/purpose boundary and preserving the composition for ordinary same-owner edits.
The bridge keeps its cache until a real platform transition or context clear; redundant external
`IMEAllowed`/unchanged `IMEPurpose` commands do not erase knowledge needed to plan
`ClearThenSet`. Focus loss and composition interruption reset the bridge cache;
`WindowEvent::Destroyed` resets that cache where present and the per-window IME
cursor/purpose/enable latches on every platform.

Immediate viewports also return their own viewport commands with the child `FullOutput`, so an
eframe immediate renderer can pre-apply `IMEAllowed` before that child publishes surrounding
text. Parent and sibling command queues are not consumed by the child.

This patch changes the public `egui_winit::process_viewport_commands` signature from the
upstream window-only form to:
`process_viewport_commands(ctx, &mut info, commands, window, &mut state, &mut actions_requested)`.
The extra `&mut State` lets `IMEAllowed` update the owning window's gate and bridge synchronously;
integrations must call it only after both the window and its `State` exist.

The workspace pins the reviewed canonical `storytold/winit` revision
`ae48c756a3b81125eb796c0cc6dccf60990d1181`. The final lock records that same immutable Git source;
the canonical lock audit found no other package drift from the qualified resolution.


### Local IME unavailable-receipt stamps (helper layer)

`ime_context::ImeMutationStamp` now carries a private optional revision on unavailable stamps.
`unavailable_at_revision`, `unavailable_revision` and the existing `unavailable` expose the
producer contract; `from_committed` and `from_surrounding_text` never attach a revision.
Available stamps still compare exact bounded text plus selection, so their identity is unchanged.
An unavailable -> unavailable receipt needs both revisions with `before < after`; a mixed
available/unavailable transition needs a revision on its unavailable side. Missing, equal,
decreasing or one-sided revisions poison the frame and clear an earlier receipt chain.
`ImeObservation` gains a private field and `unavailable_revision(rev)` builder. Available and
password observations discard the revision; password text remains unavailable and redacted.
`ContextState::baseline` and the compressed receipt chain retain stamps rather than bare
snapshots, so a revision-only unavailable change is a changed observation without a receipt.

This is the shared helper layer only. The engine-owned transaction/outcome and the WordCraft
producer adapters are separate work; no application source is changed here. Managed verification
is pending; no test result is claimed by this entry.

### Texture-delta destructor during panic unwinding

DeckCraft's strict missing-glyph regression exposed a second panic in `TexturesDelta::drop`,
which aborted the test process while the original UI failure was unwinding. The local repair
keeps the debug assertion for ordinary unhandled deltas, but suppresses that second assertion
only while the thread is already panicking. It does not count deltas as rendered or weaken the
normal ownership rule. Regression tests must preserve the original panic payload and still
reject an ordinary unhandled drop. Debug/release tests and a fresh adversarial review are required.

### Local bidi cursor affinity repair (qualification in progress)

`Galley::clamp_cursor` retains the affinity of a valid character cursor. Converting through
`LayoutCursor` otherwise loses which side of a mixed-direction boundary the cursor occupies,
so TextEdit can jump or become stuck on the next arrow-key frame. Out-of-range indices retain
the prior clamping behavior. Regressions cover both affinities, wrapped rows, out-of-range
indices, visual motion with intervening clamps, and persisted TextEdit state across idle frames.
FigCraft also exercises visual rename, selection and insertion with actual Hebrew font input.
These new checks and fresh review are pending.


### Local E4/P2b: integrated PNG clipboard status — 2026-10-24

The event path now supports bounded regular PNG copy/paste through the winit-owned Wayland
transport. `clipboard-image` implies `clipboard`; the PNG-only codec uses bounded global
encode/decode workers and memory admission. A merged PlatformOutput selects the last regular
text/image command independently of PRIMARY. Claim origins belong to the prepared input batch;
stale captures fail explicitly. A newer regular winner cancels older image work before its own
admission, including failure. Accessibility copy/cut/paste enters the same State request path.

Before this documentation update, the implementation source and required untracked modules
matched the staging snapshot qualified by `clipboard-image-smoke-20261024-025844-315945`.
The bridge/codec suite passed 124 tests and strict library/test clippy in `png-probe-build-19`;
that job then failed its native-example build for missing `winit/rwh_06`. `feature-lints-26`
passed strict native-example clippy with that feature and reduced-feature checks (the latter
retain dead-code warnings). `native-final-27` built that probe and passed 25 private-Sway checks
through real State input/output, exact external/self PNG/text, malformed/absent negatives, mixed
last-wins output, worker wakes and an unchanged external PRIMARY sentinel. The probe maps and
presents a softbuffer window; it is not a full Craft application or multi-seat acceptance test.

Other compositor/platform, slow-peer/focus-transfer, full workspace and accepted performance
gates remain open where not independently recorded. The source includes all earlier text,
selection, IME, scroll and tessellation repairs; their existing evidence is preserved separately.
The canonical immutable winit pin and lock are now aligned. Managed `canonical-lock33` and
`audit34` passed lock generation and locked/offline metadata validation; the only dependency
identity change was the qualified local winit source becoming its exact canonical Git revision.
Consumer egui-family pins and their canonical locks remain a separate landing step.
| E28 | on `craft/interact-enabled` | egui | `Popup::swallow_outside_press` (and `Memory::swallow_presses_outside`, `Memory::allow_presses_in` underneath): while an opted-in popup is shown, a primary-button press outside it reaches no widget and neither does its release, so the press that closes a popup does nothing else; presses on the popup's anchor widget, in rects given to `allow_presses_in`, and with other buttons go through; default behavior unchanged | upstreamable | craft-ui `Menu` popup, `MenuBar`, `ContextMenu` |
| E43 | `fix/numpad-key-location` | egui-winit, eframe (web), egui | `Key::Numpad*` physical variants (Enter, 0–9, operators) carried through `Event::Key::physical_key`; logical `key` still collapses to `Enter`/`Num0`…/`Plus`… so existing widgets are unaffected, except `NumpadMultiply`, which is also the logical `key` (`*` has no egui key, so no `Event::Key` was sent for it before); `Key::from_name` parses `Numpad*` names | not proposed; follows the ShiftLeft/ShiftRight/IntlBackslash physical-key precedent | apps binding numpad-specific shortcuts (SoundCraft Pro Tools parity, storytold/soundcraft#1285) |
| E47 | this commit | eframe, egui-wgpu | macOS, wgpu: while an immediate viewport's window is live-resized, its parent's pass that paints it runs at once (`EventResult::RepaintNow`), inside the resize's transaction, instead of on the next redraw; a surface is fitted to its window's size when it is painted, also when the `Resized` event is still queued (macOS asks for frames before winit delivers it) | not proposed; related emilk/egui#903 | floating panels and dialogs that stretch while resized (storytold/craft-libs#5375); with storytold/egui#67 and storytold/winit W51 |
| E48 | this commit | eframe, egui-wgpu | wgpu: an immediate viewport's window whose pass draws the same shapes at the same scale, size and transparency as its last paint isn't painted again; a redraw the OS asks for (a window shown again), a new surface, a texture change and a paint that presented nothing paint it again, and a pass whose shapes hold a paint callback or a mesh or rectangle with a user texture, nested ones included, is always painted (egui-wgpu: `Painter::paint_and_update_textures` returns `None` when it presented nothing, `Painter::has_surface`) | not proposed | VectorCraft: every immediate viewport's pass runs while one window is resized, and painting the unchanged ones made the resize miss frames |
| E49 | `fix/x11-skip-taskbar` | egui, egui-winit | X11: `ViewportBuilder::with_taskbar(false)` calls winit's `WindowAttributesExtX11::with_skip_taskbar(true)`, which sets `_NET_WM_STATE_SKIP_TASKBAR`, as it already kept a Windows window off the taskbar; a consumer that takes this patch moves its own `[patch.crates-io]` winit to storytold/winit `9a8d63bb` or later | not proposed | floating panels that stay off the Xfce and MATE taskbars; needs storytold/winit#72 |
| E50 | this commit | eframe | wgpu and glow: an immediate viewport whose window is minimized or occluded still runs its pass but is not painted or presented, as a root or deferred viewport already is not; it is painted again on its first pass after it is shown, and a window waiting for its first paint to be shown is always painted | upstreamable | WordCraft: every document window is an immediate viewport of the windowless root, and presenting to a minimized one is the likely cause of a crash in Intel's OpenGL driver for 4th generation GPUs on Windows (storytold/wordcraft#10587) |
| E52 | this commit | eframe, egui-wgpu | wgpu: `ViewportCommand::Screenshot` sent to an immediate viewport is answered: its window's next pass is painted, and the callback gets the image. The pass is painted also when it draws the same as its last paint (E48) and when its window is minimized or occluded (E50), as a root or deferred viewport's is; `RequestPaintWhileHidden` sent to an immediate viewport paints one pass the same way. A new request repaints the immediate viewport's parent so its ui renders the child even when the child window receives no redraw. A hidden parent's ui runs while an immediate viewport below it waits for such a paint. A request no paint could answer (no surface, or one without a size) stays queued for the viewport's next paint, root and deferred viewports included (egui-wgpu: `Painter::paint_and_update_textures` takes `capture_data: &mut Vec<_>` and leaves unanswered callbacks in it). Finished readbacks queue their images and callbacks, then request a repaint after releasing the queue lock. After the app's logic or ui returns, each pass, including hidden-window and logical-root logic-only passes, waits for the GPU to run its paints that took a screenshot and delivers all queued images, including readbacks finished during other submissions, so app callbacks run outside app code and a screenshot of a window that is not painted again is answered (egui-wgpu: `Painter::wait_for_screenshots`). The wait for a screenshot's submission blocks for at most one second; when the GPU has not finished it by then, the screenshot stays pending, and later passes, each requested 100 ms after the last, check the device without blocking until no screenshot readback is running. If the device is lost, both screenshot waits drop the pending screenshot without polling or requesting a recheck and still deliver completed readbacks. When the app closes, eframe calls `Painter::finish_screenshots` at the start of closing, before the documents' teardown notifications, the final save and `App::on_exit`: it waits at most one more second for a pending screenshot and calls the callbacks of finished readbacks; callbacks of readbacks that finish later are not called | emilk/egui#8743 (merged, 8446221ce0127a30ccfd9c525e98751818a11229), except painting an unchanged or hidden window, keeping unanswered requests and waiting for the screenshot's submission | WordCraft multi-window screenshots (storytold/wordcraft#6159) |
| E54 | this commit | epaint | `IntoTag` for `[u8; 4]` and `&[u8; 4]` keeps the bytes as they are (`Tag::new`, as `u32` already did) instead of `Tag::new_checked(..).expect(..)`, so a variation or feature tag copied from a font file that breaks the OpenType tag rules (an `fvar` axis tag starting with a space) no longer panics with "Invalid variation axis tag"; `&str` still panics on an invalid tag | not proposed | VectorCraft font menus exited when they drew a sample of such a face (storytold/vectorcraft#12440) |
| E55 | this commit | egui, egui-winit, egui-wgpu, eframe | Windows: `ViewportBuilder::with_owner(ViewportId)` creates the window owned by that viewport's window (winit `with_owner_window`), so it stays above it, minimizes with it and has no taskbar or Alt-Tab entry; eframe creates an owner's window before the deferred windows it owns, and a changed owner recreates the window. Windows destroys owned windows with their owner, so eframe creates a window again, at its last position and size, when its owner's window is new or gone, also through a chain of owners and for an immediate viewport in the pass that replaced its owner's window; a window that opened while its owner had no window is created again once the owner has one; the root window and owners that form a cycle get no owner (egui-winit: `OwnerHandle`, `apply_owner_to_window_attributes`, `RecreatedWindowBounds::from_info`; egui-wgpu: `Painter::remove_surface`). `ViewportBuilder::with_modal(true)` disables the owner while the window is shown, and enables it again before the window is hidden or destroyed, once no other shown modal window it owns is left (egui-winit: `DisabledOwner`). Other platforms ignore both | not proposed | dialogs in OS windows of their own (storytold/designcraft#4424): the main window covered them and each had its own taskbar entry |
| E56 | this commit | eframe | `CreationContext::owned_display_handle`: winit's `OwnedDisplayHandle` (`Clone`, `Send`, `Sync`, `'static`, `HasDisplayHandle`) for the app's display connection, `None` in kittest and on the web (wgpu and glow), so an app can hand its own Wayland connection to a clipboard library without `unsafe` | upstreamable | WordCraft: craft-platform `SystemClipboard::with_wayland_display` (storytold/wordcraft#10293, craft-libs#7183) |
| E57 | this commit | eframe | wgpu and glow: an immediate viewport's `PlatformOutput::cursor_image` is shown as a bitmap cursor, as a root or deferred viewport's already is; its output was delivered without the event loop, which dropped the image and showed `cursor_icon` | upstreamable | VectorCraft: bitmap tool cursors in detached document windows |
| E58 | this commit | egui-winit | the cached bitmap cursor keeps its `PlatformOutput::cursor_image` and is made again when the bitmap, its size or its hotspot changes; it was found by the bitmap's address alone, so the same bitmap with another hotspot kept the old click point, and a new bitmap at a freed one's address showed the old cursor | upstreamable | craft-libs#9957 review |
| E60 | this commit | epaint | a text run ends where the Unicode script changes, also when one font covers both scripts; the shaper takes a run's script from its first letter, so an Indic label that begins with Latin (`CSS ನಕಲಿಸಿ`) got no conjuncts and misplaced vowel signs. Characters without a script of their own (spaces, digits, punctuation, joiners) stay with their neighbours | upstreamable | PhotoCraft: Hindi, Gujarati, Kannada, Malayalam and Odia interface labels |
| E67 | this commit | epaint, egui, egui-wgpu, egui_glow, eframe | freed textures no longer wait for a paint that does not come: egui-wgpu frees them also when the surface gives no frame, and eframe frees them after a pass whose window is not painted (`RenderState::free_textures`, `Painter::free_textures`; wgpu, glow and web). A texture that is freed while an immediate viewport is shown is freed after the outermost pass is painted, not by the immediate viewport's paint, so the parent can still draw it. `TexturesDelta::append` keeps the image of a texture the newer changes free, since the newer shapes may draw it; `TexturesDelta::discard_freed` drops the images of freed textures once no shape needs them | upstreamable | VectorCraft: memory grew while the window was covered, and `Missing texture` with a floating panel open |
| E70 | this commit | egui | the cache of focusable widgets drops the widgets that are gone once they could be most of it; only an arrow key press did before. `replay_pass_records` adds the replayed focusable widgets to it, and the pass that closes a viewport drops the viewport's focus state and press filters | upstreamable without the replay part | VectorCraft: each closed document left memory behind |
| E71 | this commit | eframe | `EframeWinitApplication::take_error` gives back the eframe error that ended a run on the app's own event loop (`create_native`), which was only logged; of several errors, eframe keeps the first one, also for `run_native`. With `NativeOptions::run_and_return` off, the process ends with exit code 1 after an error; it was 0 | upstreamable | VectorCraft on Linux: a graphics failure at the start is retried on another adapter |
| E73 | this commit | epaint, egui_system_font_provider | text no longer panics over a font without a usable scale or over a very high glyph: a font is installed only if its `unitsPerEm` is from 16 to 16384 (`text::SUPPORTED_UNITS_PER_EM`), a glyph or a cluster larger than `MAX_GLYPH_SIZE` is skipped before its bitmap is made and keeps its advance, and a full atlas starts over at a place where the glyph fits. In a family without fonts, the overflow character (`…`) is drawn as a box like the other characters | upstreamable | #168 on `main`; VectorCraft lists the installed fonts of the system |
| E74 | this commit | egui, egui-winit | Wayland: expose active file-drag coordinates in `RawInput::file_drag_pos` from `WindowEvent::HoveredFileMoved` (scaled by `pixels_per_point`) and move them into `RawInput::file_drop_pos` on `WindowEvent::DroppedFile` so later drag or cancel events before `RawInput::take` do not overwrite or clear the drop coordinates; `file_drag_pos` clears on `WindowEvent::HoveredFileCancelled` and `file_drop_pos` moves out with `dropped_files`; a consumer that takes this patch moves its own `[patch.crates-io]` winit to `storytold/winit` `b9082742` or later | upstreamable | PhotoCraft and Craft apps on Wayland (`storytold/photocraft#10225`, needs `storytold/winit#29`) |
| E75 | this commit | egui_kittest, epaint | a test that renders with a software rasterizer waits until the frame is done; a graphics driver still gets ten seconds, also with OpenGL, whose single waits end after about two seconds. `TextureAtlas::allocate` leaves the atlas as it was when it refuses a rectangle that is too high, and refuses every such height | upstreamable | #177 on `main`; VectorCraft's rendered tests on a busy computer |

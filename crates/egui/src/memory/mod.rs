#![warn(missing_docs)] // Let's keep this file well-documented.` to memory.rs

use alloc::sync::Arc;
use core::num::NonZeroUsize;

use ahash::{HashMap, HashSet};
use epaint::emath::TSTransform;

use crate::{
    EventFilter, Id, IdMap, LayerId, Order, PointerButton, Pos2, Rangef, RawInput, Rect, Style,
    SurrenderFocusOn, Vec2, ViewportId, ViewportIdMap, ViewportIdSet, WidgetRects, area, vec2,
};

mod theme;
pub use theme::{Theme, ThemePreference};

// ----------------------------------------------------------------------------

/// The data that egui persists between frames.
///
/// This includes window positions and sizes,
/// how far the user has scrolled in a [`ScrollArea`](crate::ScrollArea) etc.
///
/// If you want this to persist when closing your app, you should serialize [`Memory`] and store it.
/// For this you need to enable the `persistence` feature.
///
/// If you want to store data for your widgets, you should look at [`Memory::data`]
#[derive(Clone, Debug)]
#[cfg_attr(feature = "persistence", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(feature = "persistence", serde(default))]
pub struct Memory {
    /// Global egui options.
    pub options: Options,

    /// This map stores some superficial state for all widgets with custom [`Id`]s.
    ///
    /// This includes storing whether a [`crate::CollapsingHeader`] is open, how far scrolled a
    /// [`crate::ScrollArea`] is, where the cursor in a [`crate::TextEdit`] is, etc.
    ///
    /// This is NOT meant to store any important data. Store that in your own structures!
    ///
    /// Each read clones the data, so keep your values cheap to clone.
    /// If you want to store a lot of data, you should wrap it in `Arc<Mutex<…>>` so it is cheap to clone.
    ///
    /// This will be saved between different program runs if you use the `persistence` feature.
    ///
    /// To store a state common for all your widgets (a singleton), use [`Id::NULL`] as the key.
    pub data: crate::util::IdTypeMap,

    // ------------------------------------------
    /// Can be used to cache computations from one frame to another.
    ///
    /// This is for saving CPU time when you have something that may take 1-100ms to compute.
    /// Very slow operations (>100ms) should instead be done async (i.e. in another thread)
    /// so as not to lock the UI thread.
    ///
    /// ```
    /// use egui::cache::{ComputerMut, FrameCache};
    ///
    /// #[derive(Default)]
    /// struct CharCounter {}
    /// impl ComputerMut<&str, usize> for CharCounter {
    ///     fn compute(&mut self, s: &str) -> usize {
    ///         s.chars().count() // you probably want to cache something more expensive than this
    ///     }
    /// }
    /// type CharCountCache<'a> = FrameCache<usize, CharCounter>;
    ///
    /// # let mut ctx = egui::Context::default();
    /// ctx.memory_mut(|mem| {
    ///     let cache = mem.caches.cache::<CharCountCache<'_>>();
    ///     assert_eq!(*cache.get("hello"), 5);
    /// });
    /// ```
    #[cfg_attr(feature = "persistence", serde(skip))]
    pub caches: crate::cache::CacheStorage,

    // ------------------------------------------
    /// new fonts that will be applied at the start of the next frame
    #[cfg_attr(feature = "persistence", serde(skip))]
    pub(crate) new_font_definitions: Option<epaint::text::FontDefinitions>,

    /// add new font that will be applied at the start of the next frame
    #[cfg_attr(feature = "persistence", serde(skip))]
    pub(crate) add_fonts: Vec<epaint::text::FontInsert>,

    // Current active viewport
    #[cfg_attr(feature = "persistence", serde(skip))]
    pub(crate) viewport_id: ViewportId,

    #[cfg_attr(feature = "persistence", serde(skip))]
    everything_is_visible: bool,

    /// Transforms per layer.
    ///
    /// Instead of using this directly, use:
    /// * [`crate::Context::set_transform_layer`]
    /// * [`crate::Context::layer_transform_to_global`]
    /// * [`crate::Context::layer_transform_from_global`]
    pub to_global: HashMap<LayerId, TSTransform>,

    // -------------------------------------------------
    // Per-viewport:
    areas: ViewportIdMap<Areas>,

    #[cfg_attr(feature = "persistence", serde(skip))]
    pub(crate) interactions: ViewportIdMap<InteractionState>,

    #[cfg_attr(feature = "persistence", serde(skip))]
    pub(crate) focus: ViewportIdMap<Focus>,

    /// Which popup-window is open on a viewport (if any)?
    /// Could be a combo box, color picker, menu, etc.
    /// Optionally stores the position of the popup (usually this would be the position where
    /// the user clicked).
    /// If position is [`None`], the popup position will be calculated based on some configuration
    /// (e.g. relative to some other widget).
    #[cfg_attr(feature = "persistence", serde(skip))]
    popups: ViewportIdMap<OpenPopup>,

    /// Layers that swallow a press outside them, from the previous pass.
    /// See [`Self::swallow_presses_outside`].
    #[cfg_attr(feature = "persistence", serde(skip))]
    press_swallowing_layers: ViewportIdMap<Vec<LayerId>>,

    /// Layers that swallow a press outside them, registered in the current pass.
    #[cfg_attr(feature = "persistence", serde(skip))]
    press_swallowing_layers_current_pass: ViewportIdMap<Vec<LayerId>>,

    /// Rectangles where presses are not swallowed, from the previous pass.
    /// See [`Self::allow_presses_in`].
    #[cfg_attr(feature = "persistence", serde(skip))]
    press_allowed_rects: ViewportIdMap<Vec<Rect>>,

    /// Rectangles where presses are not swallowed, registered in the current pass.
    #[cfg_attr(feature = "persistence", serde(skip))]
    press_allowed_rects_current_pass: ViewportIdMap<Vec<Rect>>,

    /// Whether to inform the backend to interrupt any ongoing IME composition
    /// this pass.
    #[cfg_attr(feature = "persistence", serde(skip))]
    requested_interrupt_ime: bool,

    /// Unpublished application requests survive hidden iterations and passes with no descriptor.
    #[cfg_attr(feature = "persistence", serde(skip))]
    requested_ime_resets: ViewportIdMap<crate::ImeResetId>,
}

impl Default for Memory {
    fn default() -> Self {
        let mut slf = Self {
            options: Default::default(),
            data: Default::default(),
            caches: Default::default(),
            new_font_definitions: Default::default(),
            interactions: Default::default(),
            focus: Default::default(),
            viewport_id: Default::default(),
            areas: Default::default(),
            to_global: Default::default(),
            popups: Default::default(),
            everything_is_visible: Default::default(),
            add_fonts: Default::default(),
            press_swallowing_layers: Default::default(),
            press_swallowing_layers_current_pass: Default::default(),
            press_allowed_rects: Default::default(),
            press_allowed_rects_current_pass: Default::default(),
            requested_interrupt_ime: Default::default(),
            requested_ime_resets: Default::default(),
        };
        slf.interactions.entry(slf.viewport_id).or_default();
        slf.areas.entry(slf.viewport_id).or_default();
        slf
    }
}

/// A direction in which to move the keyboard focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusDirection {
    /// Select the widget closest above the current focused widget.
    Up,

    /// Select the widget to the right of the current focused widget.
    Right,

    /// Select the widget below the current focused widget.
    Down,

    /// Select the widget to the left of the current focused widget.
    Left,

    /// Select the previous widget that had focus.
    Previous,

    /// Select the next widget that wants focus.
    Next,

    /// Don't change focus.
    #[default]
    None,
}

impl FocusDirection {
    pub(crate) fn is_cardinal(&self) -> bool {
        match self {
            Self::Up | Self::Right | Self::Down | Self::Left => true,

            Self::Previous | Self::Next | Self::None => false,
        }
    }
}

// ----------------------------------------------------------------------------

/// Some global options that you can read and write.
///
/// See also [`crate::style::DebugOptions`].
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct Options {
    /// The default style for new [`Ui`](crate::Ui):s in dark mode.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub dark_style: Arc<Style>,

    /// The default style for new [`Ui`](crate::Ui):s in light mode.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub light_style: Arc<Style>,

    /// Preference for selection between dark and light [`crate::Context::global_style`]
    /// as the active style used by all subsequent windows, panels, etc.
    ///
    /// Default: `ThemePreference::System`.
    pub theme_preference: ThemePreference,

    /// Which theme to use in case [`Self::theme_preference`] is [`ThemePreference::System`]
    /// and egui fails to detect the system theme.
    ///
    /// Default: [`crate::Theme::Dark`].
    pub fallback_theme: Theme,

    /// The current system theme, used to choose between
    /// dark and light style in case [`Self::theme_preference`] is [`ThemePreference::System`].
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) system_theme: Option<Theme>,

    /// If `true`, egui will keep the native window theme in sync with
    /// [`Self::theme_preference`] by sending a [`crate::ViewportCommand::SetTheme`]
    /// to the root viewport whenever the preference changes.
    ///
    /// This makes the native window decorations (title bar, borders, …) match the
    /// theme selected inside egui.
    ///
    /// Set this to `false` if you want to manage the native window theme yourself.
    ///
    /// This is `true` by default.
    pub sync_window_theme: bool,

    /// Global zoom factor of the UI.
    ///
    /// This is used to calculate the `pixels_per_point`
    /// for the UI as `pixels_per_point = zoom_fator * native_pixels_per_point`.
    ///
    /// The default is 1.0. Increase it to make all UI elements larger.
    ///
    /// You should call [`crate::Context::set_zoom_factor`]
    /// instead of modifying this directly!
    pub zoom_factor: f32,

    /// If `true`, egui will change the scale of the ui ([`crate::Context::zoom_factor`]) when the user
    /// presses Cmd+Plus, Cmd+Minus or Cmd+0, just like in a browser.
    ///
    /// This is `true` by default.
    ///
    /// On the web-backend of `eframe` this is set to false by default,
    /// so that the zoom shortcuts are handled exclusively by the browser,
    /// which will change the `native_pixels_per_point` (`devicePixelRatio`).
    /// You can still zoom egui independently by calling [`crate::Context::set_zoom_factor`],
    /// which will be applied on top of the browsers global zoom.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub zoom_with_keyboard: bool,

    /// Keyboard shortcuts to close the application.
    ///
    /// Pressing any of these will send [`crate::ViewportCommand::Close`]
    /// to the root viewport.
    ///
    /// Defaults to `Cmd-Q` (which is Ctrl-Q on Linux/Windows, Cmd-Q on Mac).
    /// Set to empty to disable.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub quit_shortcuts: Vec<crate::KeyboardShortcut>,

    /// Controls the tessellator.
    pub tessellation_options: epaint::TessellationOptions,

    /// If any widget moves or changes id, repaint everything.
    ///
    /// It is recommended you keep this OFF, as it may
    /// lead to endless repaints for an unknown reason. See
    /// (<https://github.com/rerun-io/rerun/issues/5018>).
    pub repaint_on_widget_change: bool,

    /// Maximum number of passes to run in one frame.
    ///
    /// Set to `1` for pure single-pass immediate mode.
    /// Set to something larger than `1` to allow multi-pass when needed.
    ///
    /// Default is `2`. This means sometimes a frame will cost twice as much,
    /// but usually only rarely (e.g. when showing a new panel for the first time).
    ///
    /// egui will usually only ever run one pass, even if `max_passes` is large.
    ///
    /// If this is `1`, [`crate::Context::request_discard`] will be ignored.
    ///
    /// Multi-pass is supported by [`crate::Context::run_ui`].
    ///
    /// See [`crate::Context::request_discard`] for more.
    pub max_passes: NonZeroUsize,

    /// This is a signal to any backend that we want the [`crate::PlatformOutput::events`] read out loud.
    ///
    /// The only change to egui is that labels can be focused by pressing tab.
    ///
    /// Screen readers are an experimental feature of egui, and not supported on all platforms.
    /// `eframe` only supports it on web.
    ///
    /// Consider using [AccessKit](https://github.com/AccessKit/accesskit) instead,
    /// which is supported by `eframe`.
    pub screen_reader: bool,

    /// The language of the user interface, as a BCP 47 tag (`"ar"`, `"pt-BR"`).
    ///
    /// egui puts it on the root of the AccessKit tree, so screen readers pick a voice for it.
    /// Integrations and widgets can read it too.
    /// Content in another language can say so with [`crate::UiBuilder::language`]
    /// or [`crate::Response::accessible_language`].
    ///
    /// Set it with [`crate::Context::set_language`]. Default: `None` (unknown).
    #[cfg_attr(feature = "serde", serde(skip))]
    pub language: Option<String>,

    /// Check reusing of [`Id`]s, and show a visual warning on screen when one is found.
    ///
    /// By default this is `true` in debug builds.
    pub warn_on_id_clash: bool,

    /// Options related to input state handling.
    pub input_options: crate::input_state::InputOptions,

    /// If `true`, `egui` will discard the loaded image data after
    /// the texture is loaded onto the GPU to reduce memory usage.
    ///
    /// In modern GPU rendering, the texture data is not required after the texture is loaded.
    ///
    /// This is beneficial when using a large number or resolution of images and there is no need to
    /// retain the image data, potentially saving a significant amount of memory.
    ///
    /// The drawback is that it becomes impossible to serialize the loaded images or render in non-GPU systems.
    ///
    /// Default is `false`.
    pub reduce_texture_memory: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dark_style: Arc::new(Theme::Dark.default_style()),
            light_style: Arc::new(Theme::Light.default_style()),
            theme_preference: Default::default(),
            fallback_theme: Theme::Dark,
            system_theme: None,
            sync_window_theme: true,
            zoom_factor: 1.0,
            zoom_with_keyboard: true,
            quit_shortcuts: vec![crate::KeyboardShortcut::new(
                crate::Modifiers::COMMAND,
                crate::Key::Q,
            )],
            tessellation_options: Default::default(),
            repaint_on_widget_change: false,

            #[expect(clippy::unwrap_used)]
            max_passes: NonZeroUsize::new(2).unwrap(),
            screen_reader: false,
            language: None,
            warn_on_id_clash: cfg!(debug_assertions),

            // Input:
            input_options: Default::default(),
            reduce_texture_memory: false,
        }
    }
}

impl Options {
    // Needs to be pub because we need to set the system_theme early in the eframe glow renderer.
    #[doc(hidden)]
    pub fn begin_pass(&mut self, new_raw_input: &RawInput) {
        self.system_theme = new_raw_input.system_theme;
    }

    /// The currently active theme (may depend on the system theme).
    pub(crate) fn theme(&self) -> Theme {
        match self.theme_preference {
            ThemePreference::Dark => Theme::Dark,
            ThemePreference::Light => Theme::Light,
            ThemePreference::System => self.system_theme.unwrap_or(self.fallback_theme),
        }
    }

    pub(crate) fn style(&self) -> &Arc<Style> {
        match self.theme() {
            Theme::Dark => &self.dark_style,
            Theme::Light => &self.light_style,
        }
    }

    pub(crate) fn style_mut(&mut self) -> &mut Arc<Style> {
        match self.theme() {
            Theme::Dark => &mut self.dark_style,
            Theme::Light => &mut self.light_style,
        }
    }
}

impl Options {
    /// Show the options in the ui.
    pub fn ui(&mut self, ui: &mut crate::Ui) {
        let theme = self.theme();

        let Self {
            dark_style, // covered above
            light_style,
            theme_preference,
            fallback_theme: _,
            system_theme: _,
            sync_window_theme,
            zoom_factor,
            zoom_with_keyboard,
            quit_shortcuts: _, // not shown in ui
            tessellation_options,
            repaint_on_widget_change,
            max_passes,
            screen_reader: _, // needs to come from the integration
            language: _,      // set by the app
            warn_on_id_clash,
            input_options,
            reduce_texture_memory,
        } = self;

        use crate::Widget as _;
        use crate::containers::CollapsingHeader;

        CollapsingHeader::new("⚙️ Options")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Max passes:");
                    ui.add(crate::DragValue::new(max_passes).range(0..=10));
                });

                ui.checkbox(
                    repaint_on_widget_change,
                    "Repaint if any widget moves or changes id",
                );

                ui.horizontal(|ui| {
                    ui.label("Zoom factor:");
                    ui.add(crate::DragValue::new(zoom_factor).range(0.10..=10.0));
                });

                ui.checkbox(
                    zoom_with_keyboard,
                    "Zoom with keyboard (Cmd +, Cmd -, Cmd 0)",
                );

                ui.checkbox(warn_on_id_clash, "Warn if two widgets have the same Id");

                ui.checkbox(reduce_texture_memory, "Reduce texture memory");
            });

        CollapsingHeader::new("🎑 Style")
            .default_open(true)
            .show(ui, |ui| {
                theme_preference.buttons(ui);

                ui.checkbox(sync_window_theme, "Sync window theme with egui theme");

                let style = Arc::make_mut(match theme {
                    Theme::Dark => dark_style,
                    Theme::Light => light_style,
                });
                style.ui(ui);
            });

        CollapsingHeader::new("✒️ Painting")
            .default_open(false)
            .show(ui, |ui| {
                tessellation_options.ui(ui);
                ui.vertical_centered(|ui| {
                    crate::reset_button(ui, tessellation_options, "Reset paint settings");
                });
            });

        CollapsingHeader::new("🖱️ Input")
            .default_open(false)
            .show(ui, |ui| {
                input_options.ui(ui);
            });

        ui.vertical_centered(|ui| crate::reset_button(ui, self, "Reset all"));
    }
}

// ----------------------------------------------------------------------------

/// The state of the interaction in egui,
/// i.e. what is being dragged.
///
/// Say there is a button in a scroll area.
/// If the user clicks the button, the button should click.
/// If the user drags the button we should scroll the scroll area.
/// Therefore, when the mouse is pressed, we register both the button
/// and the scroll area (as `click_id`/`drag_id`).
/// If the user releases the button without moving the mouse, we register it as a click on `click_id`.
/// If the cursor moves too much, we clear the `click_id` and start passing move events to `drag_id`.
#[derive(Clone, Debug, Default)]
pub(crate) struct InteractionState {
    /// A widget interested in clicks that has a mouse press on it.
    pub potential_click_id: Option<Id>,

    /// A widget interested in drags that has a mouse press on it.
    ///
    /// Note that this is set as soon as the mouse is pressed,
    /// so the widget may not yet be marked as "dragged"
    /// as that can only happen after the mouse has moved a bit
    /// (at least if the widget is interesated in both clicks and drags).
    pub potential_drag_id: Option<Id>,

    /// The button and raw modifiers that selected this pending drag owner.
    pub drag_press: Option<(crate::PointerButton, crate::Modifiers)>,
}

/// Keeps tracks of what widget has keyboard focus
#[derive(Clone, Debug, Default)]
pub(crate) struct Focus {
    /// The widget with keyboard focus (i.e. a text input field).
    focused_widget: Option<FocusWidget>,

    /// The ID of a widget that had keyboard focus during the previous frame.
    id_previous_frame: Option<Id>,

    /// The ID of a widget that had keyboard focus *two* frames ago.
    ///
    /// Kept so `Response::lost_focus` can still fire after a mid-frame
    /// focus transition (e.g. clicking a `TextEdit` that was added to
    /// the UI later than the currently focused one).
    id_two_frames_ago: Option<Id>,

    /// The ID of a widget to give the focus to in the next frame.
    id_next_frame: Option<Id>,

    /// If set, the next widget that is interested in focus will automatically get it.
    /// Probably because the user pressed Tab.
    give_to_next: bool,

    /// The last widget interested in focus.
    last_interested: Option<Id>,

    /// Set when looking for widget with navigational keys like arrows, tab, shift+tab.
    focus_direction: FocusDirection,

    /// The top-most modal layer from the previous frame.
    top_modal_layer: Option<LayerId>,

    /// The top-most modal layer from the current frame.
    top_modal_layer_current_frame: Option<LayerId>,

    /// A cache of widget IDs that are interested in focus with their layers and rectangles. It can hold some widgets
    /// that are gone.
    focus_widgets_cache: IdMap<(LayerId, Rect)>,

    /// The widgets interested in focus in this pass, in the order they first registered (the Tab order).
    candidates: Vec<FocusCandidate>,

    /// Where each of `candidates` sits in it.
    candidate_index: IdMap<usize>,
}

/// A widget interested in keyboard focus in the running pass ([`Memory::focus_candidates`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FocusCandidate {
    /// The widget.
    pub id: Id,

    /// The layer it registered in.
    pub layer: LayerId,

    /// The widget is a text edit ([`Memory::mark_text_candidate`]).
    pub text: bool,
}

/// The widget with focus.
#[derive(Clone, Copy, Debug)]
struct FocusWidget {
    pub id: Id,
    pub filter: EventFilter,

    /// The widget's own rule for a press or click elsewhere, in place of
    /// [`crate::InputOptions::surrender_focus_on`]; set with [`Memory::set_focus_surrender`].
    pub surrender: Option<SurrenderFocusOn>,
}

impl FocusWidget {
    pub fn new(id: Id) -> Self {
        Self {
            id,
            filter: Default::default(),
            surrender: None,
        }
    }
}

impl InteractionState {
    /// Are we currently clicking or dragging an egui widget?
    pub fn is_using_pointer(&self) -> bool {
        self.potential_click_id.is_some() || self.potential_drag_id.is_some()
    }
}

impl Focus {
    /// Which widget currently has keyboard focus?
    pub fn focused(&self) -> Option<Id> {
        self.focused_widget.as_ref().map(|w| w.id)
    }

    fn begin_pass(&mut self, new_input: &crate::data::input::RawInput) {
        self.id_two_frames_ago = self.id_previous_frame;
        self.id_previous_frame = self.focused();
        if let Some(id) = self.id_next_frame.take() {
            self.focused_widget = Some(FocusWidget::new(id));
        }
        let event_filter = self.focused_widget.map(|w| w.filter).unwrap_or_default();

        self.focus_direction = FocusDirection::None;
        self.candidates.clear();
        self.candidate_index.clear();

        let mut focus_requested_by_accesskit = None;

        for event in &new_input.events {
            if !event_filter.matches(event)
                && let crate::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                && let Some(cardinality) = match key {
                    crate::Key::ArrowUp if !modifiers.any() => Some(FocusDirection::Up),
                    crate::Key::ArrowRight if !modifiers.any() => Some(FocusDirection::Right),
                    crate::Key::ArrowDown if !modifiers.any() => Some(FocusDirection::Down),
                    crate::Key::ArrowLeft if !modifiers.any() => Some(FocusDirection::Left),

                    crate::Key::Tab if !modifiers.any() => Some(FocusDirection::Next),
                    crate::Key::Tab if modifiers.shift_only() => Some(FocusDirection::Previous),

                    crate::Key::Escape if !modifiers.any() => {
                        self.focused_widget = None;
                        Some(FocusDirection::None)
                    }

                    _ => None,
                }
            {
                self.focus_direction = cardinality;
            }

            if let crate::Event::AccessKitActionRequest(accesskit::ActionRequest {
                action: accesskit::Action::Focus,
                target_node,
                target_tree,
                data: None,
            }) = event
                && *target_tree == accesskit::TreeId::ROOT
            {
                focus_requested_by_accesskit = Some(*target_node);
            }
        }

        // Handle accesskit focus requests
        let newly_focused = focus_requested_by_accesskit.and_then(|node_id| {
            self.focus_widgets_cache
                .keys()
                .find(|id| id.accesskit_id() == node_id)
                .copied()
        });
        if let Some(id) = newly_focused {
            self.focused_widget = Some(FocusWidget::new(id));
            self.give_to_next = false;
            self.reset_focus();
        }
    }

    /// `covered` tells whether a widget of a layer is covered by a higher layer at a point of
    /// that layer.
    pub(crate) fn end_pass(
        &mut self,
        used_ids: &IdMap<Rect>,
        covered: impl Fn(LayerId, Pos2) -> bool,
    ) {
        if self.focus_direction.is_cardinal()
            && let Some(found_widget) = self.find_widget_in_direction(used_ids, covered)
        {
            self.focused_widget = Some(FocusWidget::new(found_widget));
        }

        if let Some(focused_widget) = self.focused_widget {
            // Allow calling `request_focus` one frame and not using it until next frame
            let recently_gained_focus = self.id_previous_frame != Some(focused_widget.id);

            if !recently_gained_focus && !used_ids.contains_key(&focused_widget.id) {
                // Dead-mans-switch: the widget with focus has disappeared!
                self.focused_widget = None;
            }
        }

        // Drop the widgets that are gone once they could be most of the cache, so that most passes scan nothing.
        // A replayed widget (`Context::replay_pass_records`) shows without registering its interest again.
        let cache = &mut self.focus_widgets_cache;
        if cache.len() > 2 * used_ids.len() + 64 {
            let registered = &self.candidate_index;
            cache.retain(|id, _| used_ids.contains_key(id) || registered.contains_key(id));
        }
        // An arrow key press scans the whole table, also the room of a much larger earlier view.
        if cache.capacity() > 4 * cache.len() + 256 {
            cache.shrink_to_fit();
        }

        self.top_modal_layer = self.top_modal_layer_current_frame.take();
    }

    pub(crate) fn had_focus_last_frame(&self, id: Id) -> bool {
        self.id_previous_frame == Some(id)
    }

    fn interested_in_focus(&mut self, id: Id, layer_id: LayerId) {
        // A widget that pre-registers (a `DragValue`) registers again under the same id: it keeps its first place.
        let next = self.candidates.len();
        if *self.candidate_index.entry(id).or_insert(next) == next {
            self.candidates.push(FocusCandidate {
                id,
                layer: layer_id,
                text: false,
            });
        }

        // The rect is updated at the end of the frame.
        self.focus_widgets_cache
            .entry(id)
            .and_modify(|(layer, _)| *layer = layer_id)
            .or_insert((layer_id, Rect::EVERYTHING));

        if self.give_to_next && !self.had_focus_last_frame(id) {
            self.focused_widget = Some(FocusWidget::new(id));
            self.give_to_next = false;
        } else if self.focused() == Some(id) {
            if self.focus_direction == FocusDirection::Next {
                self.focused_widget = None;
                self.give_to_next = true;
                self.reset_focus();
            } else if self.focus_direction == FocusDirection::Previous {
                self.id_next_frame = self.last_interested; // frame-delay so gained_focus works
                self.reset_focus();
            }
        } else if self.focus_direction == FocusDirection::Next
            && self.focused_widget.is_none()
            && !self.give_to_next
        {
            // nothing has focus and the user pressed tab - give focus to the first widgets that wants it:
            self.focused_widget = Some(FocusWidget::new(id));
            self.reset_focus();
        } else if self.focus_direction == FocusDirection::Previous
            && self.focused_widget.is_none()
            && !self.give_to_next
        {
            // nothing has focus and the user pressed Shift+Tab - give focus to the last widgets that wants it:
            self.focused_widget = self.last_interested.map(FocusWidget::new);
            self.reset_focus();
        }

        self.last_interested = Some(id);
    }

    fn set_modal_layer(&mut self, layer_id: LayerId) {
        self.top_modal_layer_current_frame = Some(layer_id);
    }

    pub(crate) fn top_modal_layer(&self) -> Option<LayerId> {
        self.top_modal_layer
    }

    fn reset_focus(&mut self) {
        self.focus_direction = FocusDirection::None;
    }

    /// A candidate covered by a higher layer at its center (`covered`) is never the target: it
    /// cannot be seen or clicked there, as a button under an open popup.
    fn find_widget_in_direction(
        &mut self,
        new_rects: &IdMap<Rect>,
        covered: impl Fn(LayerId, Pos2) -> bool,
    ) -> Option<Id> {
        // NOTE: `new_rects` here include some widgets _not_ interested in focus.

        /// * negative if `a` is left of `b`
        /// * positive if `a` is right of `b`
        /// * zero if the ranges overlap significantly
        fn range_diff(a: Rangef, b: Rangef) -> f32 {
            let has_significant_overlap = a.intersection(b).span() >= 0.5 * b.span().min(a.span());
            if has_significant_overlap {
                0.0
            } else {
                a.center() - b.center()
            }
        }

        let current_focused = self.focused_widget?;

        // In what direction we are looking for the next widget.
        let search_direction = match self.focus_direction {
            FocusDirection::Up => Vec2::UP,
            FocusDirection::Right => Vec2::RIGHT,
            FocusDirection::Down => Vec2::DOWN,
            FocusDirection::Left => Vec2::LEFT,
            _ => {
                return None;
            }
        };

        // Update cache with new rects
        self.focus_widgets_cache.retain(|id, (_, old_rect)| {
            if let Some(new_rect) = new_rects.get(id) {
                *old_rect = *new_rect;
                true // Keep the item
            } else {
                false // Remove the item
            }
        });

        let (_, current_rect) = self.focus_widgets_cache.get(&current_focused.id)?;

        let mut best_score = f32::INFINITY;
        let mut best_id = None;

        // iteration order should only matter in case of a tie, and that should be very rare
        #[expect(clippy::iter_over_hash_type)]
        for (candidate_id, (candidate_layer, candidate_rect)) in &self.focus_widgets_cache {
            if *candidate_id == current_focused.id
                || covered(*candidate_layer, candidate_rect.center())
            {
                continue;
            }

            // There is a lot of room for improvement here.
            let to_candidate = vec2(
                range_diff(candidate_rect.x_range(), current_rect.x_range()),
                range_diff(candidate_rect.y_range(), current_rect.y_range()),
            );

            let acos_angle = to_candidate.normalized().dot(search_direction);

            // Only interested in widgets that fall in a 90° cone (±45°)
            // of the search direction.
            let is_in_search_cone = 0.5_f32.sqrt() <= acos_angle;
            if is_in_search_cone {
                let distance = to_candidate.length();

                // There is a lot of room for improvement here.
                let score = distance / (acos_angle * acos_angle);

                if score < best_score {
                    best_score = score;
                    best_id = Some(*candidate_id);
                }
            }
        }

        best_id
    }
}

impl Memory {
    pub(crate) fn begin_pass(&mut self, new_raw_input: &RawInput, viewports: &ViewportIdSet) {
        profiling::function_scope!();

        self.set_viewport_id(new_raw_input.viewport_id);

        let current = self
            .press_swallowing_layers_current_pass
            .remove(&self.viewport_id)
            .unwrap_or_default();
        self.press_swallowing_layers
            .insert(self.viewport_id, current);
        let current = self
            .press_allowed_rects_current_pass
            .remove(&self.viewport_id)
            .unwrap_or_default();
        self.press_allowed_rects.insert(self.viewport_id, current);

        // Cleanup
        self.interactions.retain(|id, _| viewports.contains(id));
        self.areas.retain(|id, _| viewports.contains(id));
        self.popups.retain(|id, _| viewports.contains(id));
        self.requested_ime_resets
            .retain(|id, _| viewports.contains(id));

        self.areas.entry(self.viewport_id).or_default();

        self.requested_interrupt_ime = false;

        // self.interactions  is handled elsewhere

        self.options.begin_pass(new_raw_input);

        self.focus
            .entry(self.viewport_id)
            .or_default()
            .begin_pass(new_raw_input);
    }

    pub(crate) fn end_pass(
        &mut self,
        used_ids: &IdMap<Rect>,
        widgets: &WidgetRects,
        viewports: &ViewportIdSet,
    ) {
        self.caches.end_viewport_pass(self.viewport_id, viewports);
        self.areas_mut().end_pass();
        let areas = &self.areas[&self.viewport_id];
        let to_global = &self.to_global;
        self.focus
            .entry(self.viewport_id)
            .or_default()
            .end_pass(used_ids, |layer, pos| {
                areas.covers(layer, pos, widgets, to_global)
            });

        // Drop what is kept for viewports that closed in this pass.
        self.focus.retain(|id, _| viewports.contains(id));
        self.press_swallowing_layers
            .retain(|id, _| viewports.contains(id));
        self.press_swallowing_layers_current_pass
            .retain(|id, _| viewports.contains(id));
        self.press_allowed_rects
            .retain(|id, _| viewports.contains(id));
        self.press_allowed_rects_current_pass
            .retain(|id, _| viewports.contains(id));

        // Clean up abandoned popups.
        if let Some(popup) = self.popups.get_mut(&self.viewport_id) {
            if popup.open_this_frame {
                popup.open_this_frame = false;
            } else {
                self.popups.remove(&self.viewport_id);
            }
        }
    }

    pub(crate) fn set_viewport_id(&mut self, viewport_id: ViewportId) {
        self.viewport_id = viewport_id;
        self.caches.set_viewport_id(viewport_id);
    }

    /// The [`Areas`] of `viewport`, if it has run.
    pub(crate) fn areas_of(&self, viewport: ViewportId) -> Option<&Areas> {
        self.areas.get(&viewport)
    }

    /// Access memory of the [`Area`](crate::containers::area::Area)s, such as `Window`s.
    pub fn areas(&self) -> &Areas {
        self.areas
            .get(&self.viewport_id)
            .expect("Memory broken: no area for the current viewport")
    }

    /// Access memory of the [`Area`](crate::containers::area::Area)s, such as `Window`s.
    pub fn areas_mut(&mut self) -> &mut Areas {
        self.areas.entry(self.viewport_id).or_default()
    }

    /// Top-most layer at the given position.
    pub fn layer_id_at(&self, pos: Pos2) -> Option<LayerId> {
        let layer_id = self.areas().layer_id_at(pos, &self.to_global)?;
        if self.is_above_modal_layer(layer_id) {
            Some(layer_id)
        } else {
            self.top_modal_layer()
        }
    }

    /// An iterator over all layers. Back-to-front, top is last.
    pub fn layer_ids(&self) -> impl ExactSizeIterator<Item = LayerId> + '_ {
        self.areas().order().iter().copied()
    }

    /// Check if the layer had focus last frame.
    /// returns `true` if the layer had focus last frame, but not this one.
    pub fn had_focus_last_frame(&self, id: Id) -> bool {
        self.focus().and_then(|f| f.id_previous_frame) == Some(id)
    }

    /// Check if the widget lost keyboard focus.
    ///
    /// Returns `true` when `id` was the focused widget at the start
    /// of this frame *or* the start of the previous frame — but is
    /// not focused now. The two-frame window matters when focus
    /// transfers mid-frame: the previously-focused widget has
    /// usually already been rendered by the time another widget
    /// claims focus, so the loss signal can only reach it on its
    /// next render pass.
    pub(crate) fn lost_focus(&self, id: Id) -> bool {
        let had_recent_focus = self
            .focus()
            .map(|f| f.id_previous_frame == Some(id) || f.id_two_frames_ago == Some(id))
            .unwrap_or(false);
        had_recent_focus && !self.has_focus(id)
    }

    /// Check if the layer gained focus this frame.
    /// returns `true` if the layer gained focus this frame, but not last one.
    pub(crate) fn gained_focus(&self, id: Id) -> bool {
        !self.had_focus_last_frame(id) && self.has_focus(id)
    }

    /// Does this widget have keyboard focus?
    ///
    /// This function does not consider whether the UI as a whole (e.g. window)
    /// has the keyboard focus. That makes this function suitable for deciding
    /// widget state that should not be disrupted if the user moves away from
    /// the window and back.
    #[inline(always)]
    pub fn has_focus(&self, id: Id) -> bool {
        self.focused() == Some(id)
    }

    /// Which widget has keyboard focus?
    pub fn focused(&self) -> Option<Id> {
        self.focus()?.focused()
    }

    /// Set an event filter for a widget.
    ///
    /// This allows you to control whether the widget will loose focus
    /// when the user presses tab, arrow keys, or escape.
    ///
    /// You must first give focus to the widget before calling this.
    pub fn set_focus_lock_filter(&mut self, id: Id, event_filter: EventFilter) {
        if self.had_focus_last_frame(id)
            && self.has_focus(id)
            && let Some(focused) = &mut self.focus_mut().focused_widget
            && focused.id == id
        {
            focused.filter = event_filter;
        }
    }

    /// Give keyboard focus to a specific widget.
    /// See also [`crate::Response::request_focus`].
    ///
    /// Moving focus to a different widget interrupts IME composition.
    /// Requesting focus for the widget that already has it does not,
    /// so this can be called every frame.
    #[inline(always)]
    pub fn request_focus(&mut self, id: Id) {
        if self.focused() != Some(id) {
            self.interrupt_ime();
        }
        self.focus_mut().focused_widget = Some(FocusWidget::new(id));
    }

    /// Give keyboard focus to a specific widget, with the event filter it keeps while focused.
    ///
    /// Like [`Self::request_focus`] followed by [`Self::set_focus_lock_filter`], except that
    /// the filter applies from the next pass on: `set_focus_lock_filter` only takes effect
    /// once the widget has had focus for a pass, so e.g. an arrow key pressed in the pass after
    /// the request would still move focus away.
    pub fn request_focus_with_filter(&mut self, id: Id, event_filter: EventFilter) {
        if self.focused() != Some(id) {
            self.interrupt_ime();
        }
        self.focus_mut().focused_widget = Some(FocusWidget {
            id,
            filter: event_filter,
            surrender: None,
        });
    }

    /// Set the rule by which the focused widget `id` surrenders focus when the user presses or
    /// clicks somewhere else, in place of [`crate::InputOptions::surrender_focus_on`].
    ///
    /// Takes effect at once and lasts while `id` keeps focus: any focus change, a request
    /// for `id` itself included, goes back to the option. Does nothing if `id` has no focus.
    pub fn set_focus_surrender(&mut self, id: Id, surrender: SurrenderFocusOn) {
        if let Some(focused) = &mut self.focus_mut().focused_widget
            && focused.id == id
        {
            focused.surrender = Some(surrender);
        }
    }

    /// The rule by which the focused widget surrenders focus on a press or click elsewhere: its
    /// own ([`Self::set_focus_surrender`]), or [`crate::InputOptions::surrender_focus_on`].
    pub(crate) fn focus_surrender(&self) -> SurrenderFocusOn {
        self.focus()
            .and_then(|focus| focus.focused_widget)
            .and_then(|focused| focused.surrender)
            .unwrap_or(self.options.input_options.surrender_focus_on)
    }

    /// Defer focus until the next pass so an already rendered widget sees `gained_focus`.
    pub(crate) fn request_focus_next_frame(&mut self, id: Id) {
        if self.focused() != Some(id) {
            self.interrupt_ime();
        }
        self.focus_mut().id_next_frame = Some(id);
    }

    /// Surrender keyboard focus for a specific widget.
    /// See also [`crate::Response::surrender_focus`].
    #[inline(always)]
    pub fn surrender_focus(&mut self, id: Id) {
        let focus = self.focus_mut();
        if focus.focused() == Some(id) {
            focus.focused_widget = None;
        }
    }

    /// Stop offering keyboard focus for a specific widget.
    #[inline(always)]
    pub fn ignore_focus(&mut self, id: Id) {
        let focus = self.focus_mut();
        focus.focus_widgets_cache.remove(&id);
        if focus.focused() == Some(id) {
            focus.focused_widget = None;
        }
    }

    /// Move keyboard focus in a specific direction.
    pub fn move_focus(&mut self, direction: FocusDirection) {
        self.focus_mut().focus_direction = direction;
    }

    /// Returns true if
    /// - this layer is the top-most modal layer or above it
    /// - there is no modal layer
    pub fn is_above_modal_layer(&self, layer_id: LayerId) -> bool {
        if let Some(modal_layer) = self.focus().and_then(|f| f.top_modal_layer) {
            matches!(
                self.areas().compare_order(layer_id, modal_layer),
                core::cmp::Ordering::Equal | core::cmp::Ordering::Greater
            )
        } else {
            true
        }
    }

    /// Does this layer allow interaction?
    /// Returns true if
    ///  - the layer is not behind a modal layer
    ///  - the [`Order`] allows interaction
    pub fn allows_interaction(&self, layer_id: LayerId) -> bool {
        let is_above_modal_layer = self.is_above_modal_layer(layer_id);
        let ordering_allows_interaction = layer_id.order.allow_interaction();
        is_above_modal_layer && ordering_allows_interaction
    }

    /// Register this widget as being interested in getting keyboard focus.
    /// This will allow the user to select it with tab and shift-tab.
    /// This is normally done automatically when handling interactions,
    /// but it is sometimes useful to pre-register interest in focus,
    /// e.g. before deciding which type of underlying widget to use,
    /// as in the [`crate::DragValue`] widget, so a widget can be focused
    /// and rendered correctly in a single frame.
    ///
    /// Pass in the `layer_id` of the layer that the widget is in.
    #[inline(always)]
    pub fn interested_in_focus(&mut self, id: Id, layer_id: LayerId) {
        if !self.allows_interaction(layer_id) {
            return;
        }
        self.focus_mut().interested_in_focus(id, layer_id);
    }

    /// A replayed widget can get focus by an arrow key or an accessibility request again. It is no focus candidate.
    pub(crate) fn replay_focusable(&mut self, id: Id, layer_id: LayerId, rect: Rect) {
        if self.allows_interaction(layer_id) {
            let cache = &mut self.focus_mut().focus_widgets_cache;
            cache.insert(id, (layer_id, rect));
        }
    }

    /// The widgets interested in keyboard focus in this pass of the running viewport, in the order they first
    /// registered ([`Self::interested_in_focus`]): egui's own Tab order. Cleared when the viewport's next pass begins.
    pub fn focus_candidates(&self) -> &[FocusCandidate] {
        self.focus()
            .map_or(&[], |focus| focus.candidates.as_slice())
    }

    /// Marks the widget `id`, interested in focus in this pass, as a text edit ([`FocusCandidate::text`]).
    /// [`crate::TextEdit`] marks itself.
    pub fn mark_text_candidate(&mut self, id: Id) {
        let focus = self.focus_mut();
        if let Some(&index) = focus.candidate_index.get(&id)
            && let Some(candidate) = focus.candidates.get_mut(index)
        {
            candidate.text = true;
        }
    }

    /// The event filter of the widget with keyboard focus ([`Self::set_focus_lock_filter`],
    /// [`Self::request_focus_with_filter`]); `None` when no widget has focus.
    pub fn focus_lock_filter(&self) -> Option<EventFilter> {
        self.focus()?.focused_widget.map(|widget| widget.filter)
    }

    /// The navigation request after applying the focused widget's event filter.
    pub(crate) fn focus_direction(&self) -> FocusDirection {
        self.focus()
            .map_or(FocusDirection::None, |focus| focus.focus_direction)
    }

    /// Limit focus to widgets on the given layer and above.
    /// If this is called multiple times per frame, the top layer wins.
    pub fn set_modal_layer(&mut self, layer_id: LayerId) {
        if let Some(current) = self.focus().and_then(|f| f.top_modal_layer_current_frame)
            && matches!(
                self.areas().compare_order(layer_id, current),
                core::cmp::Ordering::Less
            )
        {
            return;
        }

        self.focus_mut().set_modal_layer(layer_id);
    }

    /// Get the top modal layer (from the previous frame).
    pub fn top_modal_layer(&self) -> Option<LayerId> {
        self.focus()?.top_modal_layer()
    }

    /// Stop editing the active [`TextEdit`](crate::TextEdit) (if any).
    #[inline(always)]
    pub fn stop_text_input(&mut self) {
        self.focus_mut().focused_widget = None;
    }

    /// Forget window positions, sizes etc.
    /// Can be used to auto-layout windows.
    pub fn reset_areas(&mut self) {
        #[expect(clippy::iter_over_hash_type)]
        for area in self.areas.values_mut() {
            *area = Default::default();
        }
    }

    /// While this layer is shown every pass, a primary-button pointer press outside it (and outside every other layer
    /// that called this) reaches no widget, and neither does the release that ends it:
    /// no widget is hovered-and-pressed, dragged or clicked by it.
    ///
    /// This is for popups that close on the press itself, where the press should do nothing else.
    /// The layer's area rectangle from the previous pass decides what is outside.
    /// Presses inside the layer are unaffected, and so is the hover state.
    /// Presses with other buttons are never swallowed, so a secondary press can still
    /// reach the widget that opened a context menu. See also [`Self::allow_presses_in`].
    ///
    /// Call it every pass the layer is shown. The effect starts in the next pass
    /// and ends in the first pass after the layer stops calling it.
    pub fn swallow_presses_outside(&mut self, layer_id: LayerId) {
        let layers = self
            .press_swallowing_layers_current_pass
            .entry(self.viewport_id)
            .or_default();
        if !layers.contains(&layer_id) {
            layers.push(layer_id);
        }
    }

    /// Let primary-button presses in this rectangle through, even while a layer that called
    /// [`Self::swallow_presses_outside`] is shown, e.g. the widget that opened a popup.
    ///
    /// Call it every pass; the rectangle is in global coordinates and takes effect in the next pass.
    pub fn allow_presses_in(&mut self, rect: Rect) {
        self.press_allowed_rects_current_pass
            .entry(self.viewport_id)
            .or_default()
            .push(rect);
    }

    /// Is a press with this button at this position swallowed by [`Self::swallow_presses_outside`]?
    pub(crate) fn press_is_swallowed(&self, pos: Pos2, button: PointerButton) -> bool {
        if button != PointerButton::Primary {
            return false;
        }
        if self
            .press_allowed_rects
            .get(&self.viewport_id)
            .is_some_and(|rects| rects.iter().any(|rect| rect.contains(pos)))
        {
            return false;
        }
        let Some(layers) = self.press_swallowing_layers.get(&self.viewport_id) else {
            return false;
        };
        !layers.is_empty()
            && !layers.iter().any(|layer_id| {
                self.area_rect(layer_id.id)
                    .is_some_and(|rect| rect.contains(pos))
            })
    }

    /// Obtain the previous rectangle of an area.
    pub fn area_rect(&self, id: Id) -> Option<Rect> {
        self.areas().get(id).map(|state| state.rect())
    }

    pub(crate) fn interaction(&self) -> &InteractionState {
        self.interactions
            .get(&self.viewport_id)
            .expect("Failed to get interaction")
    }

    pub(crate) fn interaction_mut(&mut self) -> &mut InteractionState {
        self.interactions.entry(self.viewport_id).or_default()
    }

    pub(crate) fn focus(&self) -> Option<&Focus> {
        self.focus.get(&self.viewport_id)
    }

    pub(crate) fn focus_mut(&mut self) -> &mut Focus {
        self.focus.entry(self.viewport_id).or_default()
    }

    /// Check if the widget owns IME events.
    ///
    /// A widget should only consume IME events if this returns `true`. At most
    /// one widget can own IME events for each frame.
    #[inline(always)]
    pub fn owns_ime_events(&self, id: Id) -> bool {
        // Note: Even if the IME is being interrupted in the current frame, we
        // should not return `false` here, since we still need
        // `PlatformOutput::ime` to be set in such cases.

        self.has_focus(id)
    }

    /// Interrupt the current IME composition, if any.
    pub fn interrupt_ime(&mut self) {
        self.requested_interrupt_ime = true;
    }

    pub(crate) fn request_ime_reset(&mut self, viewport: ViewportId) -> Option<crate::ImeResetId> {
        let request = crate::ImeResetId::allocate(viewport)?;
        self.requested_ime_resets.insert(viewport, request);
        Some(request)
    }

    pub(crate) fn take_ime_reset(&mut self, viewport: ViewportId) -> Option<crate::ImeResetId> {
        self.requested_ime_resets.remove(&viewport)
    }

    pub(crate) fn pending_ime_reset(&self, viewport: ViewportId) -> Option<crate::ImeResetId> {
        self.requested_ime_resets.get(&viewport).copied()
    }

    pub(crate) fn should_interrupt_ime(&self) -> bool {
        self.requested_interrupt_ime
    }
}

/// State of an open popup.
#[derive(Clone, Copy, Debug)]
struct OpenPopup {
    /// Id of the popup.
    id: Id,

    /// Optional position of the popup.
    pos: Option<Pos2>,

    /// Whether this popup was still open this frame. Otherwise it's considered abandoned and `Memory::popup` will be cleared.
    open_this_frame: bool,
}

impl OpenPopup {
    /// Create a new `OpenPopup`.
    fn new(id: Id, pos: Option<Pos2>) -> Self {
        Self {
            id,
            pos,
            open_this_frame: true,
        }
    }
}

/// ## Popup state (internal API)
///
/// Used by [`crate::Popup`].
impl Memory {
    pub(crate) fn is_popup_open(&self, popup_id: Id) -> bool {
        self.popups
            .get(&self.viewport_id)
            .is_some_and(|state| state.id == popup_id)
            || self.everything_is_visible()
    }

    pub(crate) fn any_popup_open(&self) -> bool {
        self.popups.contains_key(&self.viewport_id) || self.everything_is_visible()
    }

    pub(crate) fn open_popup(&mut self, popup_id: Id) {
        self.popups
            .insert(self.viewport_id, OpenPopup::new(popup_id, None));
    }

    pub(crate) fn keep_popup_open(&mut self, popup_id: Id) {
        if let Some(state) = self.popups.get_mut(&self.viewport_id)
            && state.id == popup_id
        {
            state.open_this_frame = true;
        }
    }

    pub(crate) fn open_popup_at(&mut self, popup_id: Id, pos: impl Into<Option<Pos2>>) {
        self.popups
            .insert(self.viewport_id, OpenPopup::new(popup_id, pos.into()));
    }

    pub(crate) fn popup_position(&self, id: Id) -> Option<Pos2> {
        let state = self.popups.get(&self.viewport_id)?;
        if state.id == id { state.pos } else { None }
    }

    pub(crate) fn close_all_popups(&mut self) {
        self.popups.clear();
    }

    pub(crate) fn close_popup(&mut self, popup_id: Id) {
        if self.is_popup_open(popup_id) {
            self.popups.remove(&self.viewport_id);
        }
    }

    pub(crate) fn toggle_popup(&mut self, popup_id: Id) {
        if self.is_popup_open(popup_id) {
            self.close_popup(popup_id);
        } else {
            self.open_popup(popup_id);
        }
    }
}

impl Memory {
    /// If true, all windows, menus, tooltips, etc., will be visible at once.
    ///
    /// This is useful for testing, benchmarking, pre-caching, etc.
    ///
    /// Experimental feature!
    #[inline(always)]
    pub fn everything_is_visible(&self) -> bool {
        self.everything_is_visible
    }

    /// If true, all windows, menus, tooltips etc are to be visible at once.
    ///
    /// This is useful for testing, benchmarking, pre-caching, etc.
    ///
    /// Experimental feature!
    pub fn set_everything_is_visible(&mut self, value: bool) {
        self.everything_is_visible = value;
    }
}

// ----------------------------------------------------------------------------

/// Map containing the index of each layer in the order list, for quick lookups.
type OrderMap = HashMap<LayerId, usize>;

/// Keeps track of [`Area`](crate::containers::area::Area)s, which are free-floating [`Ui`](crate::Ui)s.
/// These [`Area`](crate::containers::area::Area)s can be in any [`Order`].
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct Areas {
    areas: IdMap<area::AreaState>,

    visible_areas_last_frame: ahash::HashSet<LayerId>,
    visible_areas_current_frame: ahash::HashSet<LayerId>,

    // ----------------------------
    // Everything below this is general to all layers, not just areas.
    // TODO(emilk): move this to a separate struct.
    /// Back-to-front,  top is last.
    order: Vec<LayerId>,

    /// Inverse of [`Self::order`], calculated at the end of the frame.
    order_map: OrderMap,

    /// When an area wants to be on top, it is assigned here.
    /// This is used to reorder the layers at the end of the frame.
    /// If several layers want to be on top, they will keep their relative order.
    /// This means closing three windows and then reopening them all in one frame
    /// results in them being sent to the top and keeping their previous internal order.
    wants_to_be_on_top: ahash::HashSet<LayerId>,

    /// The sublayers that each layer has.
    ///
    /// The parent sublayer is moved directly above the child sublayers in the ordering.
    sublayers: ahash::HashMap<LayerId, HashSet<LayerId>>,

    /// Layers ordered by the caller for this pass, bottom first. See [`Self::set_layer_order`].
    layer_order: Vec<LayerId>,
}

impl Areas {
    pub(crate) fn count(&self) -> usize {
        self.areas.len()
    }

    pub(crate) fn get(&self, id: Id) -> Option<&area::AreaState> {
        self.areas.get(&id)
    }

    pub(crate) fn get_mut(&mut self, id: Id) -> Option<&mut area::AreaState> {
        self.areas.get_mut(&id)
    }

    /// Can the user interact with this layer or it's widgets, or do clicks go straight through it?
    pub(crate) fn is_interactable(&self, layer_id: LayerId) -> bool {
        self.get(layer_id.id).is_none_or(|area| area.interactable)
    }

    /// All layers back-to-front, top is last.
    pub(crate) fn order(&self) -> &[LayerId] {
        &self.order
    }

    /// Compare the order of two layers, based on the order list from last frame.
    ///
    /// May return [`std::cmp::Ordering::Equal`] if the layers are not in the order list.
    pub(crate) fn compare_order(&self, a: LayerId, b: LayerId) -> core::cmp::Ordering {
        // Sort by layer `order` first and use `order_map` to resolve disputes.
        // If `order_map` only contains one layer ID, then the other one will be
        // lower because `None < Some(x)`.
        match a.order.cmp(&b.order) {
            core::cmp::Ordering::Equal => self.order_map.get(&a).cmp(&self.order_map.get(&b)),
            cmp => cmp,
        }
    }

    /// Set the state of the area of the given layer for this pass.
    ///
    /// [`crate::Area`] does this for you. Call it yourself for a layer you show without an
    /// [`crate::Area`] (e.g. with [`crate::UiBuilder::layer_id`]) that should still be found by
    /// [`Self::layer_id_at`], so that it gets the hover and the scroll wheel over its rectangle
    /// instead of the layers behind it.
    ///
    /// The rectangle is [`crate::AreaState::rect`], in the coordinates of the layer
    /// (before any [`crate::Context::set_transform_layer`]).
    /// If [`crate::AreaState::interactable`] is `false`, the pointer goes through the layer.
    ///
    /// Call this every pass the layer is shown.
    /// Once you stop, the layer is still found for one more pass, like an [`crate::Area`] that is no longer shown.
    pub fn set_state(&mut self, layer_id: LayerId, state: area::AreaState) {
        self.visible_areas_current_frame.insert(layer_id);
        self.areas.insert(layer_id.id, state);
        if !self.order.contains(&layer_id) {
            self.order.push(layer_id);
        }
    }

    /// Top-most layer at the given position.
    pub fn layer_id_at(
        &self,
        pos: Pos2,
        layer_to_global: &HashMap<LayerId, TSTransform>,
    ) -> Option<LayerId> {
        for layer in self.order.iter().rev() {
            if self.is_visible(layer)
                && let Some(state) = self.areas.get(&layer.id)
            {
                let mut rect = state.rect();
                if state.interactable {
                    if let Some(to_global) = layer_to_global.get(layer) {
                        rect = *to_global * rect;
                    }

                    if rect.contains(pos) {
                        return Some(*layer);
                    }
                }
            }
        }
        None
    }

    /// Whether a higher layer covers `layer` at `pos`, in `layer`'s coordinates: a layer above
    /// `layer` whose area holds `pos`, as [`Self::layer_id_at`] finds areas, and that holds an
    /// interactive widget (one that senses a click or a drag), as a popup, a menu or a window
    /// does. The area's own background widget is not one, so an area with nothing to work with
    /// in it, such as a transparent overlay, covers nothing. A layer never covers itself, and a
    /// non-interactable layer (a tooltip) covers nothing.
    pub(crate) fn covers(
        &self,
        layer: LayerId,
        pos: Pos2,
        widgets: &WidgetRects,
        layer_to_global: &HashMap<LayerId, TSTransform>,
    ) -> bool {
        let to_global = |layer: LayerId| layer_to_global.get(&layer).copied();
        let pos = to_global(layer).map_or(pos, |to_global| to_global * pos);
        self.order.iter().any(|&above| {
            above != layer
                && self.compare_order(above, layer) == core::cmp::Ordering::Greater
                && self.is_visible(&above)
                && self.areas.get(&above.id).is_some_and(|state| {
                    state.interactable
                        && to_global(above)
                            .map_or_else(|| state.rect(), |to_global| to_global * state.rect())
                            .contains(pos)
                })
                && widgets.get_layer(above).any(|widget| {
                    widget.sense.interactive() && widget.id != area::background_widget_id(above)
                })
        })
    }

    pub fn visible_last_frame(&self, layer_id: &LayerId) -> bool {
        self.visible_areas_last_frame.contains(layer_id)
    }

    pub fn is_visible(&self, layer_id: &LayerId) -> bool {
        self.visible_areas_last_frame.contains(layer_id)
            || self.visible_areas_current_frame.contains(layer_id)
    }

    pub fn visible_layer_ids(&self) -> ahash::HashSet<LayerId> {
        core::iter::chain(
            &self.visible_areas_last_frame,
            &self.visible_areas_current_frame,
        )
        .copied()
        .collect()
    }

    pub(crate) fn visible_windows(&self) -> impl Iterator<Item = (LayerId, &area::AreaState)> {
        self.visible_layer_ids()
            .into_iter()
            .filter(|layer| layer.order == crate::Order::Middle)
            .filter(|&layer| !self.is_sublayer(&layer))
            .filter_map(|layer| Some((layer, self.get(layer.id)?)))
    }

    pub fn move_to_top(&mut self, layer_id: LayerId) {
        self.visible_areas_current_frame.insert(layer_id);
        self.wants_to_be_on_top.insert(layer_id);

        if !self.order.contains(&layer_id) {
            self.order.push(layer_id);
        }
    }

    /// Mark the `child` layer as a sublayer of `parent`.
    ///
    /// Sublayers are moved directly above the parent layer at the end of the frame. This is mainly
    /// intended for adding a new [Area](crate::Area) inside a [Window](crate::Window), and a
    /// [`crate::Popup`] makes its area a sublayer of the layer it opened from.
    ///
    /// Sublayers nest: a layer ends followed by its whole sublayer tree, depth first.
    ///
    /// The two layers must have the same [`LayerId::order`].
    pub fn set_sublayer(&mut self, parent: LayerId, child: LayerId) {
        debug_assert_eq!(
            parent.order, child.order,
            "DEBUG ASSERT: Trying to set sublayers across layers of different order ({:?}, {:?}), which is currently undefined behavior in egui",
            parent.order, child.order
        );

        self.sublayers.entry(parent).or_default().insert(child);

        // Make sure the layers are in the order list:
        if !self.order.contains(&parent) {
            self.order.push(parent);
        }
        if !self.order.contains(&child) {
            self.order.push(child);
        }
    }

    /// Put the given layers above every other layer of the same [`Order`], bottom first.
    ///
    /// Applied at the end of the pass, after egui's own ordering (including
    /// [`Self::move_to_top`] and [`Self::set_sublayer`]), so those only reorder the layers
    /// that are not in the list. The unlisted sublayers of a listed layer, nested ones included,
    /// move with it and sit directly above it; a listed sublayer takes its own list place, with
    /// its own unlisted sublayers. Layers keep their [`Order`]: a listed `Middle` layer stays
    /// below every `Foreground` layer. Unlisted layers keep their relative order, and ids
    /// that are not known layers are ignored.
    ///
    /// The list is consumed by the end of the pass. Call it every pass.
    pub fn set_layer_order(&mut self, layers: &[LayerId]) {
        self.layer_order.clear();
        self.layer_order.extend_from_slice(layers);
    }

    pub fn top_layer_id(&self, order: Order) -> Option<LayerId> {
        self.order
            .iter()
            .rfind(|layer| layer.order == order && !self.is_sublayer(layer))
            .copied()
    }

    /// If this layer is the sublayer of another layer, return the parent.
    pub fn parent_layer(&self, layer_id: LayerId) -> Option<LayerId> {
        self.sublayers.iter().find_map(|(parent, children)| {
            if children.contains(&layer_id) {
                Some(*parent)
            } else {
                None
            }
        })
    }

    /// All the child layers of this layer.
    pub fn child_layers(&self, layer_id: LayerId) -> impl Iterator<Item = LayerId> + '_ {
        self.sublayers.get(&layer_id).into_iter().flatten().copied()
    }

    pub(crate) fn is_sublayer(&self, layer: &LayerId) -> bool {
        self.parent_layer(*layer).is_some()
    }

    pub(crate) fn end_pass(&mut self) {
        let Self {
            visible_areas_last_frame,
            visible_areas_current_frame,
            order,
            wants_to_be_on_top,
            sublayers,
            layer_order,
            ..
        } = self;

        core::mem::swap(visible_areas_last_frame, visible_areas_current_frame);
        visible_areas_current_frame.clear();

        order.sort_by_key(|layer| (layer.order, wants_to_be_on_top.contains(layer)));
        wants_to_be_on_top.clear();

        // Each layer is followed by its whole sublayer tree, depth first, siblings in the order
        // sorted above.
        let sublayers = core::mem::take(sublayers);
        let sorted = core::mem::take(order);
        let shown: ahash::HashSet<LayerId> = sorted.iter().copied().collect();
        let has_parent = |layer: &LayerId| {
            sublayers
                .iter()
                .any(|(parent, children)| children.contains(layer) && shown.contains(parent))
        };
        let mut placed: ahash::HashSet<LayerId> = Default::default();
        for &layer in &sorted {
            if !has_parent(&layer) {
                push_tree(layer, &sorted, &sublayers, &[], &mut placed, order);
            }
        }
        if placed.len() < sorted.len() {
            // A cycle of sublayers has no root: its members end last, each still in its `Order`.
            for &layer in &sorted {
                push_tree(layer, &sorted, &sublayers, &[], &mut placed, order);
            }
            order.sort_by_key(|layer| layer.order);
        }

        // Move the listed layers to the end, in list order, each followed by its unlisted
        // sublayer tree (a listed sublayer carries its own tree at its list place); the stable
        // sort then puts them above the unlisted layers of their own `Order`.
        let mut listed: Vec<LayerId> = Vec::new();
        for layer in core::mem::take(layer_order) {
            if order.contains(&layer) && !listed.contains(&layer) {
                listed.push(layer);
            }
        }
        if !listed.is_empty() {
            let mut moved = Vec::new();
            for &parent in &listed {
                push_tree(
                    parent,
                    order,
                    &sublayers,
                    &listed,
                    &mut Default::default(),
                    &mut moved,
                );
            }
            order.retain(|layer| !moved.contains(layer));
            order.extend(moved);
            order.sort_by_key(|layer| layer.order);
        }

        self.order_map = self
            .order
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i))
            .collect();
    }
}

/// Pushes `layer` and its sublayer tree onto `out`, depth first, siblings in their `sorted` order.
/// The tree leaves out the sublayers in `stop` and their own trees.
fn push_tree(
    layer: LayerId,
    sorted: &[LayerId],
    sublayers: &ahash::HashMap<LayerId, HashSet<LayerId>>,
    stop: &[LayerId],
    placed: &mut ahash::HashSet<LayerId>,
    out: &mut Vec<LayerId>,
) {
    if !placed.insert(layer) {
        return;
    }
    out.push(layer);
    if let Some(children) = sublayers.get(&layer) {
        for &child in sorted
            .iter()
            .filter(|l| children.contains(*l) && !stop.contains(*l))
        {
            push_tree(child, sorted, sublayers, stop, placed, out);
        }
    }
}

// ----------------------------------------------------------------------------

// Compile-time check that `Memory` is `Send + Sync` on every target.
// Deliberately not a `#[test]`: tests never run on wasm, but `cargo check` does.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Memory>();
};

/// How many widgets the focus cache holds.
#[cfg(test)]
fn cached_focus_widgets(ctx: &crate::Context) -> usize {
    ctx.memory(|mem| {
        mem.focus()
            .map_or(0, |focus| focus.focus_widgets_cache.len())
    })
}

/// The widgets of documents that never show again do not add up in the focus cache.
#[test]
fn focus_cache_drops_widgets_that_are_gone() {
    let ctx = crate::Context::default();
    let mut most = 0;
    for document in 0..500 {
        ctx.run_ui(Default::default(), |ui| {
            ui.push_id(document, |ui| {
                let _ = ui.button("first");
                let _ = ui.button("second");
            });
        })
        .drop_without_applying_deltas();
        most = most.max(cached_focus_widgets(&ctx));
    }
    assert!(
        most < 100,
        "the cache stays small: {most} for 1000 widgets that showed"
    );
}

/// A pass drops widgets that are gone only once they could be most of the cache. One that registers without a rect
/// stays.
#[test]
fn focus_cache_drops_many_widgets_at_once() {
    let layer = LayerId::background();
    for (gone, kept) in [(10, 11), (100, 1)] {
        let mut focus = Focus::default();
        focus.begin_pass(&RawInput::default());
        for index in 0..gone {
            focus.interested_in_focus(Id::unique(("gone", index)), layer);
        }
        let used = (0..gone).map(|index| (Id::unique(("gone", index)), Rect::ZERO));
        focus.end_pass(&used.collect(), |_, _| false);
        assert_eq!(focus.focus_widgets_cache.len(), gone);

        let shown = Id::unique("shown");
        focus.begin_pass(&RawInput::default());
        focus.interested_in_focus(shown, layer);
        focus.end_pass(&IdMap::default(), |_, _| false);
        assert_eq!(focus.focus_widgets_cache.len(), kept, "after {gone} left");
        assert!(focus.focus_widgets_cache.contains_key(&shown));
    }
}

/// The pass that closes a viewport drops its focus and its press filters.
#[test]
fn state_of_closed_viewports_is_dropped() {
    let ctx = crate::Context::default();
    let kept = || {
        ctx.memory(|mem| {
            [
                mem.focus.len(),
                mem.press_swallowing_layers.len(),
                mem.press_allowed_rects.len(),
            ]
        })
    };
    let run = |document: Option<usize>| {
        ctx.run_ui(Default::default(), |ui| {
            if let Some(document) = document {
                let id = ViewportId::from_hash_of(document);
                let builder = crate::ViewportBuilder::default();
                ui.ctx().show_viewport_immediate(id, builder, |_, _| {});
            }
        })
        .drop_without_applying_deltas();
    };
    ctx.set_embed_viewports(false);
    crate::Context::set_immediate_viewport_renderer(|ctx, viewport| {
        let mut input = RawInput {
            viewport_id: viewport.ids.this,
            ..Default::default()
        };
        for ids in [viewport.ids, crate::ViewportIdPair::ROOT] {
            let info = crate::ViewportInfo {
                parent: Some(ids.parent),
                ..Default::default()
            };
            input.viewports.insert(ids.this, info);
        }
        let mut show = viewport.viewport_ui_cb;
        ctx.run_ui(input, |ui| show(ui))
            .drop_without_applying_deltas();
    });
    for document in 0..10 {
        run(Some(document));
        assert_eq!(kept(), [2; 3], "the root and the open one");
    }
    run(None);
    assert_eq!(kept(), [1; 3], "the root alone");
}

/// A replayed widget that did not show for some passes can get focus by an arrow key again.
#[test]
fn a_replayed_widget_that_returns_takes_arrow_keys() {
    replays_after_a_large_view(2, true);
}

/// A replayed widget registers no interest in focus, and an arrow key still finds it after a much larger view is gone.
#[test]
fn focus_cache_keeps_replayed_widgets() {
    replays_after_a_large_view(2, false);
}

/// An arrow key in the first pass after a much larger view drops its widgets and their room too.
#[test]
fn focus_cache_shrinks_after_an_arrow_key() {
    replays_after_a_large_view(0, false);
}

/// Shows a large view, then replays its first two widgets alone, `idle` times before the pass with an arrow key. With
/// `hidden`, a pass that shows nothing comes first.
#[cfg(test)]
fn replays_after_a_large_view(idle: usize, hidden: bool) {
    let ctx = crate::Context::default();
    let arrow = crate::Event::Key {
        key: crate::Key::ArrowDown,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: crate::Modifiers::NONE,
    };
    let mut kept = None;
    let mut ids = [Id::NULL; 2];
    ctx.run_ui(Default::default(), |ui| {
        let mark = ui.ctx().pass_mark();
        ids = [ui.button("first").id, ui.button("second").id];
        kept = Some(ui.ctx().pass_records_since(&mark));
        for _ in 0..1000 {
            let _ = ui.button("gone");
        }
    })
    .drop_without_applying_deltas();
    let kept = kept.expect("the pass ran");
    assert!(cached_focus_widgets(&ctx) > 1000, "every button is cached");
    if hidden {
        ctx.run_ui(Default::default(), |_| {})
            .drop_without_applying_deltas();
        assert_eq!(cached_focus_widgets(&ctx), 0, "no button shows");
    }

    ctx.memory_mut(|mem| mem.request_focus(ids[0]));
    for pass in 0..=idle {
        let events = if pass == idle {
            vec![arrow.clone()]
        } else {
            vec![]
        };
        let input = crate::RawInput {
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            let shift = crate::RecordShift::none(ui.clip_rect());
            ui.ctx().replay_pass_records(&kept, &shift);
        })
        .drop_without_applying_deltas();
        assert_eq!(
            cached_focus_widgets(&ctx),
            2,
            "the buttons that are gone are dropped"
        );
        let room = ctx.memory(|mem| {
            mem.focus()
                .map_or(0, |focus| focus.focus_widgets_cache.capacity())
        });
        assert!(room < 100, "their room is freed: {room}");
    }
    assert_eq!(ctx.memory(|mem| mem.focused()), Some(ids[1]));
}

// Regression test for https://github.com/emilk/egui/issues/2142.
#[test]
fn lost_focus_fires_after_mid_frame_focus_transfer() {
    use crate::data::input::RawInput;
    let a = Id::unique("A");
    let b = Id::unique("B");
    let mut focus = Focus::default();
    let raw = RawInput::default();

    fn lost_focus_check(focus: &Focus, id: Id) -> bool {
        let was_focused =
            focus.id_previous_frame == Some(id) || focus.id_two_frames_ago == Some(id);
        was_focused && focus.focused() != Some(id)
    }

    // Frame N-1
    {
        focus.begin_pass(&raw);
        focus.focused_widget = Some(FocusWidget::new(a));
    }

    // Frame N: `A` is focused at start; user clicks `B` mid-frame
    {
        focus.begin_pass(&raw);
        assert_eq!(focus.id_previous_frame, Some(a));
        assert!(!lost_focus_check(&focus, a));
        focus.focused_widget = Some(FocusWidget::new(b));
    }

    // Frame N+1: `A` deferred lost_focus signal must fire
    {
        focus.begin_pass(&raw);
        assert_eq!(focus.id_two_frames_ago, Some(a));
        assert_eq!(focus.id_previous_frame, Some(b));
        assert!(lost_focus_check(&focus, a), "`A` lost_focus must fire");
        assert!(!lost_focus_check(&focus, b));
    }

    // Frame N+2
    {
        focus.begin_pass(&raw);
        assert!(
            !lost_focus_check(&focus, a),
            "A's lost_focus must stop firing once the two-frame window passes",
        );
    }
}

#[test]
fn request_focus_with_filter_applies_the_filter_from_the_next_pass() {
    use crate::data::input::RawInput;
    let id = Id::unique("A");
    let arrow_right = RawInput {
        events: vec![crate::Event::Key {
            key: crate::Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }],
        ..Default::default()
    };
    let arrows = EventFilter {
        horizontal_arrows: true,
        ..Default::default()
    };

    let mut memory = Memory::default();
    memory.request_focus(id);
    memory.set_focus_lock_filter(id, arrows); // Too early: `id` had no focus last pass.
    memory.focus_mut().begin_pass(&arrow_right);
    assert_eq!(memory.focus_direction(), FocusDirection::Right);

    let mut memory = Memory::default();
    memory.request_focus_with_filter(id, arrows);
    memory.focus_mut().begin_pass(&arrow_right);
    assert_eq!(memory.focus_direction(), FocusDirection::None);
    assert!(memory.has_focus(id));
}

#[test]
fn order_map_total_ordering() {
    let mut layers = [
        LayerId::new(Order::Tooltip, Id::unique("a")),
        LayerId::new(Order::Background, Id::unique("b")),
        LayerId::new(Order::Background, Id::unique("c")),
        LayerId::new(Order::Tooltip, Id::unique("d")),
        LayerId::new(Order::Background, Id::unique("e")),
        LayerId::new(Order::Background, Id::unique("f")),
        LayerId::new(Order::Tooltip, Id::unique("g")),
    ];
    let mut areas = Areas::default();

    // skip some of the layers
    for &layer in &layers[3..] {
        areas.set_state(layer, crate::AreaState::default());
    }
    areas.end_pass(); // sort layers

    // Sort layers
    layers.sort_by(|&a, &b| areas.compare_order(a, b));

    // Assert that `areas.compare_order()` forms a total ordering
    let mut equivalence_classes = vec![0];
    let mut i = 0;
    for &[a, b] in layers.array_windows() {
        assert!(a.order <= b.order, "does not follow LayerId.order");
        if areas.compare_order(a, b) != core::cmp::Ordering::Equal {
            i += 1;
        }
        equivalence_classes.push(i);
    }
    assert_eq!(layers.len(), equivalence_classes.len());
    for (&l1, c1) in core::iter::zip(&layers, &equivalence_classes) {
        for (&l2, c2) in core::iter::zip(&layers, &equivalence_classes) {
            assert_eq!(
                c1.cmp(c2),
                areas.compare_order(l1, l2),
                "not a total ordering",
            );
        }
    }
}

#[test]
fn set_state_makes_layer_hit_testable() {
    let ctx = crate::Context::default();
    let layer_id = LayerId::new(Order::Foreground, Id::unique("layer"));
    let rect = Rect::from_min_size(crate::pos2(10.0, 20.0), vec2(100.0, 50.0));
    let outside = crate::pos2(200.0, 200.0);

    let run_pass = |register: bool| {
        let mut found = (None, None);
        let output = ctx.run_ui(Default::default(), |ui| {
            if register {
                ui.memory_mut(|mem| {
                    mem.areas_mut().set_state(
                        layer_id,
                        area::AreaState {
                            pivot_pos: Some(rect.min),
                            size: Some(rect.size()),
                            ..Default::default()
                        },
                    );
                });
            }
            found = (
                ui.ctx().layer_id_at(rect.center()),
                ui.ctx().layer_id_at(outside),
            );
        });
        output.drop_without_applying_deltas();
        found
    };

    let (inside, outside) = run_pass(true);
    assert_eq!(inside, Some(layer_id), "found over its rect");
    assert_ne!(outside, Some(layer_id), "not found outside of its rect");

    let (inside, _) = run_pass(false);
    assert_eq!(inside, Some(layer_id), "still found the pass after");

    let (inside, _) = run_pass(false);
    assert_ne!(inside, Some(layer_id), "gone once no longer registered");
}

#[test]
fn requested_ime_resets_are_isolated_per_viewport_and_do_not_replace_stock_interrupt() {
    let mut memory = Memory::default();
    let root = crate::ViewportId::ROOT;
    let other = crate::ViewportId::from_hash_of("reset memory other");
    let old = memory.request_ime_reset(root).unwrap();
    let newer = memory.request_ime_reset(root).unwrap();
    let separate = memory.request_ime_reset(other).unwrap();
    assert_ne!(old, newer);
    memory.interrupt_ime();
    assert!(memory.should_interrupt_ime());
    assert_eq!(memory.take_ime_reset(other), Some(separate));
    assert_eq!(memory.take_ime_reset(root), Some(newer));
    assert_eq!(memory.take_ime_reset(root), None);
    assert_eq!(memory.take_ime_reset(other), None);
}

#[test]
fn pending_ime_reset_is_the_request_the_next_ime_output_carries() {
    let ctx = crate::Context::default();
    let root = crate::ViewportId::ROOT;
    let other = crate::ViewportId::from_hash_of("pending reset other");
    let mut seen = (None, None, None);
    let output = ctx.run_ui(Default::default(), |ui| {
        let request = ui.ctx().request_ime_reset(root);
        let separate = ui.ctx().request_ime_reset(other);
        seen = (request, ui.ctx().pending_ime_reset(root), separate);
        let rect = Rect::from_min_size(crate::pos2(10.0, 10.0), vec2(50.0, 20.0));
        ui.ctx().output_mut(|output| {
            output.ime = Some(crate::output::IMEOutput::new(
                Id::unique("editor"),
                1,
                crate::IMEPurpose::Normal,
                rect,
                rect,
            ));
        });
    });
    let (request, pending, separate) = seen;
    assert!(request.is_some());
    assert_eq!(pending, request, "the pass sees its unpublished request");
    let published = output
        .platform_output
        .ime
        .as_ref()
        .and_then(|ime| ime.reset_request);
    output.drop_without_applying_deltas();
    assert_eq!(published, request, "the pass's IME output carries it");
    assert_eq!(
        ctx.pending_ime_reset(root),
        None,
        "nothing is pending once published"
    );
    assert_eq!(
        ctx.pending_ime_reset(other),
        separate,
        "another viewport's request stays pending"
    );
}

#[test]
fn arrow_focus_skips_widgets_covered_by_a_higher_layer() {
    use crate::{Area, Event, Key, Modifiers, Sense};
    let ctx = crate::Context::default();
    let button = Id::unique("covered button");
    let button_rect = Rect::from_min_max(crate::pos2(228.0, 31.0), crate::pos2(254.0, 57.0));
    // A popup list over the button, then off it under a non-interactable tooltip.
    let run = |popup_y: f32, key: Option<Key>| {
        let mut input = RawInput::default();
        if let Some(key) = key {
            input.events.push(Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        }
        let mut entries = Vec::new();
        let output = ctx.run_ui(input, |ui| {
            ui.interact(button_rect, button, Sense::click());
            Area::new(Id::unique("popup"))
                .order(Order::Foreground)
                .fixed_pos(crate::pos2(201.0, popup_y))
                .constrain(false)
                .show(ui.ctx(), |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    for _ in 0..2 {
                        entries.push(
                            ui.allocate_exact_size(vec2(104.0, 22.0), Sense::click())
                                .1
                                .id,
                        );
                    }
                });
            Area::new(Id::unique("tooltip"))
                .order(Order::Tooltip)
                .interactable(false)
                .fixed_pos(button_rect.min - vec2(10.0, 10.0))
                .show(ui.ctx(), |ui| {
                    ui.allocate_exact_size(vec2(60.0, 60.0), Sense::hover());
                });
        });
        output.drop_without_applying_deltas();
        entries
    };
    let focused = || ctx.memory(|memory| memory.focused());

    for _ in 0..3 {
        run(18.0, None);
    }
    let entries = run(18.0, None);
    ctx.memory_mut(|memory| memory.request_focus(entries[0]));
    run(18.0, None);
    run(18.0, Some(Key::ArrowDown));
    assert_eq!(
        focused(),
        Some(entries[1]),
        "Down goes to the popup's next entry, in its own layer, not to the covered button"
    );
    run(18.0, Some(Key::ArrowUp));
    assert_eq!(focused(), Some(entries[0]), "and Up comes back");

    for _ in 0..3 {
        run(-20.0, None);
    }
    ctx.memory_mut(|memory| memory.request_focus(entries[1]));
    run(-20.0, None);
    run(-20.0, Some(Key::ArrowDown));
    assert_eq!(
        focused(),
        Some(button),
        "an uncovered widget of another layer stays a target, under a tooltip too"
    );
}

#[test]
fn arrow_focus_passes_under_an_area_with_no_widgets() {
    use crate::{Area, Event, Key, Modifiers, Sense};
    let ctx = crate::Context::default();
    let left = Id::unique("left button");
    let right = Id::unique("right button");
    let at = |x: f32| Rect::from_min_size(crate::pos2(x, 100.0), vec2(60.0, 24.0));
    // A full-window interactable overlay above the buttons that holds no widget of its own.
    let run = |key: Option<Key>| {
        let mut input = RawInput::default();
        if let Some(key) = key {
            input.events.push(Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        }
        let output = ctx.run_ui(input, |ui| {
            ui.interact(at(100.0), left, Sense::click());
            ui.interact(at(200.0), right, Sense::click());
            Area::new(Id::unique("overlay"))
                .order(Order::Foreground)
                .fixed_pos(crate::pos2(0.0, 0.0))
                .constrain(false)
                .show(ui.ctx(), |ui| {
                    ui.allocate_space(vec2(1000.0, 1000.0));
                });
        });
        output.drop_without_applying_deltas();
    };
    for _ in 0..3 {
        run(None);
    }
    ctx.memory_mut(|memory| memory.request_focus(left));
    run(None);
    run(Some(Key::ArrowRight));
    assert_eq!(
        ctx.memory(|memory| memory.focused()),
        Some(right),
        "an area with no widget over the buttons covers neither of them"
    );
}

#[cfg(test)]
mod layer_order_tests {
    use super::*;

    fn layer(order: Order, name: &str) -> LayerId {
        LayerId::new(order, Id::unique(name))
    }

    fn areas_with(layers: &[LayerId]) -> Areas {
        let mut areas = Areas::default();
        for &l in layers {
            areas.set_state(l, area::AreaState::default());
        }
        areas.end_pass();
        areas
    }

    #[test]
    fn listed_layers_end_above_unlisted_in_list_order() {
        let [a, b, c, u1, u2, bg] = [
            layer(Order::Foreground, "a"),
            layer(Order::Foreground, "b"),
            layer(Order::Foreground, "c"),
            layer(Order::Foreground, "u1"),
            layer(Order::Foreground, "u2"),
            layer(Order::Background, "bg"),
        ];
        let unknown = layer(Order::Foreground, "unknown");
        let mut areas = areas_with(&[a, u1, b, u2, c, bg]);
        areas.set_layer_order(&[c, unknown, b, a, b]);
        areas.end_pass();
        assert_eq!(areas.order(), [bg, u1, u2, c, b, a]);
        assert_eq!(areas.compare_order(a, u2), core::cmp::Ordering::Greater);

        // The list is consumed: the next pass keeps the order.
        areas.end_pass();
        assert_eq!(areas.order(), [bg, u1, u2, c, b, a]);
    }

    #[test]
    fn unlisted_sublayer_follows_its_listed_parent() {
        let [parent, child, other, u1, u2] = [
            layer(Order::Foreground, "parent"),
            layer(Order::Foreground, "child"),
            layer(Order::Foreground, "other"),
            layer(Order::Foreground, "u1"),
            layer(Order::Foreground, "u2"),
        ];
        let mut areas = areas_with(&[u1, parent, u2, other, child]);
        areas.set_sublayer(parent, child);
        areas.set_layer_order(&[parent, other]);
        areas.end_pass();
        assert_eq!(areas.order(), [u1, u2, parent, child, other]);
    }

    #[test]
    fn nested_sublayers_follow_their_listed_root() {
        let [root, child, grandchild, unlisted, other] = [
            layer(Order::Foreground, "root"),
            layer(Order::Foreground, "child"),
            layer(Order::Foreground, "grandchild"),
            layer(Order::Foreground, "unlisted"),
            layer(Order::Foreground, "other"),
        ];
        let mut areas = areas_with(&[root, unlisted, grandchild, other, child]);
        areas.set_sublayer(child, grandchild);
        areas.set_sublayer(root, child);
        areas.set_layer_order(&[root, other]);
        areas.end_pass();
        assert_eq!(areas.order(), [unlisted, root, child, grandchild, other]);

        // A listed sublayer carries its own unlisted tree, once, at its list place.
        let mut areas = areas_with(&[root, unlisted, grandchild, child]);
        areas.set_sublayer(child, grandchild);
        areas.set_sublayer(root, child);
        areas.set_layer_order(&[root, child]);
        areas.end_pass();
        assert_eq!(areas.order(), [unlisted, root, child, grandchild]);
    }

    #[test]
    fn a_popup_stays_above_the_layer_it_opened_from() {
        let ctx = crate::Context::default();
        let [a, b] = [layer(Order::Foreground, "a"), layer(Order::Foreground, "b")];
        let popup = |from: LayerId| Id::unique(("popup", from));
        let run = |list: &[LayerId], opened_from: LayerId| {
            let output = ctx.run_ui(Default::default(), |ui| {
                for at in [a, b] {
                    crate::Area::new(at.id)
                        .order(at.order)
                        .show(ui.ctx(), |ui| {
                            ui.label("area");
                            if at == opened_from {
                                crate::Popup::new(
                                    popup(at),
                                    ui.ctx().clone(),
                                    Pos2::ZERO,
                                    ui.layer_id(),
                                )
                                .show(|ui| ui.label("popup"));
                            }
                        });
                }
                ui.ctx().set_layer_order(list);
            });
            output.drop_without_applying_deltas();
        };
        let order = || {
            ctx.memory(|mem| {
                mem.layer_ids()
                    .filter(|l| l.order == Order::Foreground && mem.areas().is_visible(l))
                    .collect::<Vec<_>>()
            })
        };

        for _ in 0..2 {
            run(&[a, b], a);
        }
        let popup_a = LayerId::new(Order::Foreground, popup(a));
        assert_eq!(
            order(),
            [a, popup_a, b],
            "a popup from a lower listed layer stays with it"
        );

        for _ in 0..2 {
            run(&[a, b], b);
        }
        let popup_b = LayerId::new(Order::Foreground, popup(b));
        assert_eq!(order(), [a, b, popup_b]);
    }

    #[test]
    fn listed_layer_stays_below_a_higher_order() {
        let listed = layer(Order::Middle, "listed");
        let unlisted_fg = layer(Order::Foreground, "fg");
        let unlisted_mid = layer(Order::Middle, "mid");
        let mut areas = areas_with(&[unlisted_fg, listed, unlisted_mid]);
        areas.set_layer_order(&[listed]);
        areas.end_pass();
        assert_eq!(areas.order(), [unlisted_mid, listed, unlisted_fg]);
    }

    #[test]
    fn raise_on_press_moves_only_unlisted_layers() {
        let [a, b, u1, u2] = [
            layer(Order::Foreground, "a"),
            layer(Order::Foreground, "b"),
            layer(Order::Foreground, "u1"),
            layer(Order::Foreground, "u2"),
        ];
        let mut areas = areas_with(&[a, b, u1, u2]);
        // A press raises the listed layer `a` and the unlisted `u1`.
        areas.move_to_top(a);
        areas.move_to_top(u1);
        areas.set_layer_order(&[a, b]);
        areas.end_pass();
        assert_eq!(areas.order(), [u2, u1, a, b]);
    }

    #[test]
    fn modal_gate_follows_the_list() {
        let ctx = crate::Context::default();
        let modal = layer(Order::Foreground, "modal");
        let other = layer(Order::Foreground, "other");
        let run = |list: &[LayerId]| {
            let output = ctx.run_ui(Default::default(), |ui| {
                ui.memory_mut(|mem| {
                    mem.areas_mut().set_state(modal, area::AreaState::default());
                    mem.areas_mut().set_state(other, area::AreaState::default());
                    mem.set_modal_layer(modal);
                });
                ui.ctx().set_layer_order(list);
            });
            output.drop_without_applying_deltas();
        };
        let above = |layer| ctx.memory(|mem| mem.is_above_modal_layer(layer));

        // Passes two apart: the modal layer and the order are read from the previous pass.
        run(&[modal, other]);
        run(&[modal, other]);
        assert!(
            above(modal) && above(other),
            "a layer above the modal is allowed"
        );

        run(&[other, modal]);
        run(&[other, modal]);
        assert!(above(modal));
        assert!(
            !above(other),
            "a layer the list puts below the modal is gated"
        );
    }
}

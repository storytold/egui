use ahash::HashMap;

use crate::{Id, IdMap, LayerId, Rect, Sense, WidgetInfo};

/// Exact raw modifier combinations admitted by a primary-pointer-only widget.
///
/// No platform aliases or logical/sticky modifiers are inferred. Hosts can explicitly union
/// combinations after applying their own policy. Keyboard activation is unaffected.
/// The default and [`Self::NONE`] admit no combinations; ordinary interaction APIs remain unrestricted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct PrimaryModifiers(u32);

impl PrimaryModifiers {
    /// Admit no primary presses or hover.
    pub const NONE: Self = Self(0);

    /// Admit every raw modifier combination, but not a secondary/middle press.
    pub const ALL: Self = Self(u32::MAX);

    /// Admit exactly these five raw egui modifier flags.
    ///
    /// Match what the backend reports. For example, on Windows and Linux, egui-winit
    /// reports Ctrl as both `ctrl` and `command`, so use
    /// `PrimaryModifiers::exact(Modifiers::CTRL | Modifiers::COMMAND)` there.
    pub const fn exact(modifiers: crate::Modifiers) -> Self {
        Self(modifier_bit(modifiers))
    }

    /// Explicit union; no Ctrl/Command equivalence is introduced.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether this exact raw combination is admitted.
    pub const fn accepts(self, modifiers: crate::Modifiers) -> bool {
        self.0 & modifier_bit(modifiers) != 0
    }
}
const fn modifier_bit(m: crate::Modifiers) -> u32 {
    let index = (m.alt as u32)
        | ((m.ctrl as u32) << 1)
        | ((m.shift as u32) << 2)
        | ((m.mac_cmd as u32) << 3)
        | ((m.command as u32) << 4);
    1 << index
}

/// Used to store each widget's [Id], [Rect] and [Sense] each frame.
///
/// Used to check which widget gets input when a user clicks somewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WidgetRect {
    /// The globally unique widget id.
    ///
    /// For interactive widgets, this better be globally unique.
    /// If not there will be weird bugs,
    /// and also big red warning test on the screen in debug builds
    /// (see [`crate::Options::warn_on_id_clash`]).
    ///
    /// You can ensure globally unique ids using [`crate::Ui::push_id`].
    ///
    /// For the [`WidgetRect`] of a [`crate::Ui`] this is the
    /// [`crate::Ui::unique_id`] of that [`crate::Ui`].
    pub id: Id,

    /// The [`crate::Ui::unique_id`] of the parent [`crate::Ui`] that hosts this widget.
    ///
    /// Used by debug checks to distinguish true id-instability from
    /// cascading id shifts caused by a parent Ui's auto-id changing.
    pub parent_id: Id,

    /// What layer the widget is on.
    pub layer_id: LayerId,

    /// The full widget rectangle, in local layer coordinates.
    pub rect: Rect,

    /// Where the widget is, in local layer coordinates.
    ///
    /// This is after clipping with the parent ui clip rect.
    pub interact_rect: Rect,

    /// How the widget responds to interaction.
    ///
    /// Note: if [`Self::enabled`] is `false`, then
    /// the widget _effectively_ doesn't sense anything,
    /// but can still have the same `Sense`.
    /// This is because the sense informs the styling of the widget,
    /// but we don't want to change the style when a widget is disabled
    /// (that is handled by the `Painter` directly).
    pub sense: Sense,

    /// Is the widget enabled?
    pub enabled: bool,

    /// Is the widget visible?
    ///
    /// Invisible widgets (see [`crate::Ui::is_visible`]) are not exposed to accessibility.
    pub visible: bool,
}

impl WidgetRect {
    pub fn transform(self, transform: emath::TSTransform) -> Self {
        let Self {
            id,
            parent_id,
            layer_id,
            rect,
            interact_rect,
            sense,
            enabled,
            visible,
        } = self;
        Self {
            id,
            parent_id,
            layer_id,
            rect: transform * rect,
            interact_rect: transform * interact_rect,
            sense,
            enabled,
            visible,
        }
    }
}

/// How to handle multiple calls to [`crate::Response::interact`] and [`crate::Ui::interact_opt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InteractOptions {
    /// If we call interact on the same widget multiple times,
    /// should we move it to the top on subsequent calls?
    pub move_to_top: bool,

    /// If `false`, the widget is disabled even if its [`crate::Ui`] is enabled:
    /// it senses no input and reports itself disabled.
    ///
    /// Unlike [`crate::Ui::disable`], this does not fade what the [`crate::Ui`] paints,
    /// and needs no child [`crate::Ui`] (which would shift the auto-ids of later widgets).
    ///
    /// Only used by [`crate::Ui::interact_opt`].
    pub enabled: bool,

    /// Does Space act as a click while the widget has keyboard focus?
    ///
    /// Enter always does. Set this to `false` for a link, which Space doesn't activate
    /// (Space scrolls the page in a browser).
    ///
    /// Applies to the response of this call; [`crate::Context::read_response`] uses the default.
    pub activate_on_space: bool,
}

impl Default for InteractOptions {
    fn default() -> Self {
        Self {
            move_to_top: false,
            enabled: true,
            activate_on_space: true,
        }
    }
}

/// Stores the [`WidgetRect`]s of all widgets generated during a single egui update/frame.
///
/// All [`crate::Ui`]s have a [`WidgetRect`]. It is created in [`crate::Ui::new`] with [`Rect::NOTHING`]
/// and updated with the correct [`Rect`] when the [`crate::Ui`] is dropped.
#[derive(Default, Clone)]
pub struct WidgetRects {
    /// All widgets, in painting order.
    by_layer: HashMap<LayerId, Vec<WidgetRect>>,

    /// All widgets, by id, and their order in their respective layer
    by_id: IdMap<(usize, WidgetRect)>,

    /// When each widget of `by_layer` took its place there, as a count of placements in the pass: rising along each
    /// layer, since a widget always takes its place at the top. [`crate::Context::pass_records_since`] finds what a part
    /// of the pass placed by it.
    placed: HashMap<LayerId, Vec<u64>>,

    /// How many placements the pass has made.
    placements: u64,

    pub(crate) primary_modifiers: IdMap<PrimaryModifiers>,

    /// Info about some widgets.
    ///
    /// Only filled in if the widget is interacted with,
    /// or if this is a debug build.
    infos: IdMap<WidgetInfo>,
}

impl PartialEq for WidgetRects {
    fn eq(&self, other: &Self) -> bool {
        self.by_layer == other.by_layer && self.primary_modifiers == other.primary_modifiers
    }
}

impl WidgetRects {
    /// All known layers with widgets.
    pub fn layer_ids(&self) -> impl ExactSizeIterator<Item = LayerId> + '_ {
        self.by_layer.keys().copied()
    }

    pub fn layers(&self) -> impl Iterator<Item = (&LayerId, &[WidgetRect])> + '_ {
        self.by_layer
            .iter()
            .map(|(layer_id, rects)| (layer_id, &rects[..]))
    }

    #[inline]
    pub fn get(&self, id: Id) -> Option<&WidgetRect> {
        self.by_id.get(&id).map(|(_, w)| w)
    }

    /// In which layer, and in which order in that layer?
    pub fn order(&self, id: Id) -> Option<(LayerId, usize)> {
        self.by_id.get(&id).map(|(idx, w)| (w.layer_id, *idx))
    }

    #[inline]
    pub fn contains(&self, id: Id) -> bool {
        self.by_id.contains_key(&id)
    }

    /// All widgets in this layer, sorted back-to-front.
    #[inline]
    pub fn get_layer(&self, layer_id: LayerId) -> impl Iterator<Item = &WidgetRect> + '_ {
        self.by_layer.get(&layer_id).into_iter().flatten()
    }

    /// Enabled widgets in this layer that can take keyboard focus, in the order they were added.
    pub(crate) fn focusable_widgets_in_layer(
        &self,
        layer_id: LayerId,
    ) -> impl Iterator<Item = Id> + '_ {
        self.get_layer(layer_id)
            .filter(|widget| widget.enabled && widget.sense.is_focusable())
            .map(|widget| widget.id)
    }

    /// Clear the contents while retaining allocated memory.
    pub fn clear(&mut self) {
        let Self {
            by_layer,
            by_id,
            infos,
            placed,
            placements,
            primary_modifiers,
        } = self;

        #[expect(clippy::iter_over_hash_type)]
        for rects in by_layer.values_mut() {
            rects.clear();
        }
        #[expect(clippy::iter_over_hash_type)]
        for at in placed.values_mut() {
            at.clear();
        }
        *placements = 0;

        by_id.clear();

        infos.clear();
        primary_modifiers.clear();
    }

    /// Insert the given widget rect in the given layer.
    pub fn insert(&mut self, layer_id: LayerId, widget_rect: WidgetRect, options: InteractOptions) {
        self.insert_with_primary_modifiers(layer_id, widget_rect, options, None);
    }

    pub(crate) fn insert_with_primary_modifiers(
        &mut self,
        layer_id: LayerId,
        widget_rect: WidgetRect,
        options: InteractOptions,
        incoming: Option<PrimaryModifiers>,
    ) {
        if incoming.is_some() || !self.primary_modifiers.is_empty() {
            let previous = self.get(widget_rect.id);
            let replace = previous.is_none_or(|old| !old.visible && widget_rect.visible);
            let combined = if replace {
                incoming
            } else {
                // Registrations union their admissions just as they union their senses.
                // A pre-existing unrestricted registration must remain unrestricted.
                self.primary_modifiers
                    .get(&widget_rect.id)
                    .and_then(|a| incoming.map(|b| a.union(b)))
            };
            if let Some(combined) = combined {
                self.primary_modifiers.insert(widget_rect.id, combined);
            } else {
                self.primary_modifiers.remove(&widget_rect.id);
            }
        }
        let Self {
            by_layer,
            by_id,
            infos: _,
            placed,
            placements,
            primary_modifiers: _,
        } = self;

        let InteractOptions {
            move_to_top,
            enabled: _,
            activate_on_space: _,
        } = options;

        let mut shift_layer_index_after = None;

        let layer_widgets = by_layer.entry(layer_id).or_default();
        let layer_placed = placed.entry(layer_id).or_default();

        match by_id.entry(widget_rect.id) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                // A new widget
                let idx_in_layer = layer_widgets.len();
                entry.insert((idx_in_layer, widget_rect));
                layer_widgets.push(widget_rect);
                layer_placed.push(*placements);
                *placements += 1;
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                // This is a known widget, but we might need to update it!
                // e.g. calling `response.interact(…)` to add more interaction.
                let (idx_in_layer, existing) = entry.get_mut();

                // A visible widget that only an invisible `Ui` (a sizing pass) registered so far is registered for
                // real now: it is the new widget, and takes its place above what registered since, as a new one does.
                let real = !existing.visible && widget_rect.visible;
                if real {
                    *existing = WidgetRect {
                        layer_id: existing.layer_id,
                        ..widget_rect
                    };
                } else {
                    existing.rect = widget_rect.rect; // last wins
                    existing.interact_rect = widget_rect.interact_rect; // last wins
                    existing.sense |= widget_rect.sense;
                    existing.enabled |= widget_rect.enabled;
                    existing.visible |= widget_rect.visible;
                }

                if existing.layer_id == widget_rect.layer_id {
                    if move_to_top || real {
                        layer_widgets.remove(*idx_in_layer);
                        layer_placed.remove(*idx_in_layer);
                        shift_layer_index_after = Some(*idx_in_layer);
                        *idx_in_layer = layer_widgets.len();
                        layer_widgets.push(*existing);
                        layer_placed.push(*placements);
                        *placements += 1;
                    } else {
                        layer_widgets[*idx_in_layer] = *existing;
                    }
                } else if cfg!(debug_assertions) {
                    panic!(
                        "DEBUG ASSERT: Widget {:?} changed layer_id during the frame from {:?} to {:?}",
                        widget_rect.id, existing.layer_id, widget_rect.layer_id
                    );
                }
            }
        }

        if let Some(shift_start) = shift_layer_index_after {
            #[expect(clippy::needless_range_loop)]
            for i in shift_start..layer_widgets.len() {
                let w = &layer_widgets[i];
                if let Some((idx_in_by_id, _)) = by_id.get_mut(&w.id) {
                    *idx_in_by_id = i;
                }
            }
        }
    }

    /// How many placements the pass has made: what [`Self::placed_since`] takes.
    pub(crate) fn placements(&self) -> u64 {
        self.placements
    }

    /// The widgets of `layer` that took their place after the first `from` placements of the pass, back to front.
    pub(crate) fn placed_since(&self, layer: LayerId, from: u64) -> &[WidgetRect] {
        let (Some(rects), Some(placed)) = (self.by_layer.get(&layer), self.placed.get(&layer))
        else {
            return &[];
        };
        &rects[placed.partition_point(|at| *at < from)..]
    }

    pub fn set_info(&mut self, id: Id, info: WidgetInfo) {
        self.infos.insert(id, info);
    }

    pub fn info(&self, id: Id) -> Option<&WidgetInfo> {
        self.infos.get(&id)
    }
}

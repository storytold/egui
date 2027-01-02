use alloc::collections::BTreeMap;
use core::fmt::Debug;

use crate::{
    Event, RawInput, TouchId, TouchPhase,
    data::input::TouchDeviceId,
    emath::{Pos2, Vec2, normalized_angle},
};

/// All you probably need to know about a multi-touch gesture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MultiTouchInfo {
    /// Point in time when the gesture started.
    pub start_time: f64,

    /// Position of the pointer at the time the gesture started.
    pub start_pos: Pos2,

    /// Center position of the current gesture (average of all touch points).
    pub center_pos: Pos2,

    /// Number of touches (fingers) on the surface. Value is ≥ 2 since for a single touch no
    /// [`MultiTouchInfo`] is created.
    pub num_touches: usize,

    /// Proportional zoom factor (pinch gesture).
    /// * `zoom = 1`: no change
    /// * `zoom < 1`: pinch together
    /// * `zoom > 1`: pinch spread
    pub zoom_delta: f32,

    /// 2D non-proportional zoom factor (pinch gesture).
    ///
    /// For horizontal pinches, this will return `[z, 1]`,
    /// for vertical pinches this will return `[1, z]`,
    /// and otherwise this will return `[z, z]`,
    /// where `z` is the zoom factor:
    /// * `zoom = 1`: no change
    /// * `zoom < 1`: pinch together
    /// * `zoom > 1`: pinch spread
    pub zoom_delta_2d: Vec2,

    /// Rotation in radians. Moving fingers around each other will change this value. This is a
    /// relative value, comparing the orientation of fingers in the current frame with the previous
    /// frame. If all fingers are resting, this value is `0.0`.
    pub rotation_delta: f32,

    /// Relative movement (comparing previous frame and current frame) of the average position of
    /// all touch points. Without movement this value is `Vec2::ZERO`.
    ///
    /// Note that this may not necessarily be measured in screen points (although it _will_ be for
    /// most mobile devices). In general (depending on the touch device), touch coordinates cannot
    /// be directly mapped to the screen. A touch always is considered to start at the position of
    /// the pointer, but touch movement is always measured in the units delivered by the device,
    /// and may depend on hardware and system settings.
    pub translation_delta: Vec2,

    /// Current force of the touch (average of the forces of the individual fingers). This is a
    /// value in the interval `[0.0 .. =1.0]`.
    ///
    /// Note 1: A value of `0.0` either indicates a very light touch, or it means that the device
    /// is not capable of measuring the touch force at all.
    ///
    /// Note 2: Just increasing the physical pressure without actually moving the finger may not
    /// necessarily lead to a change of this value.
    pub force: f32,
}

/// The current state (for a specific touch device) of touch events and gestures.
#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub(crate) struct TouchState {
    /// Technical identifier of the touch device. This is used to identify relevant touch events
    /// for this [`TouchState`] instance.
    device_id: TouchDeviceId,

    /// Active touches, if any.
    ///
    /// `TouchId` is the unique identifier of the touch. It is valid as long as the finger/pen touches the surface. The
    /// next touch will receive a new unique ID.
    ///
    /// Refer to [`ActiveTouch`].
    active_touches: BTreeMap<TouchId, ActiveTouch>,

    /// If a gesture has been recognized (i.e. when exactly two fingers touch the surface), this
    /// holds state information
    gesture_state: Option<GestureState>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
struct GestureState {
    start_time: f64,
    start_pointer_pos: Pos2,
    pinch_type: PinchType,
    previous: Option<DynGestureState>,
    current: DynGestureState,
}

/// Gesture data that can change over time
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
struct DynGestureState {
    /// used for proportional zooming
    avg_distance: f32,

    /// used for non-proportional zooming
    avg_abs_distance2: Vec2,

    avg_pos: Pos2,

    avg_force: f32,

    heading: f32,
}

/// Describes an individual touch (finger or digitizer) on the touch surface. Instances exist as
/// long as the finger/pen touches the surface.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
struct ActiveTouch {
    /// Current position of this touch, in device coordinates (not necessarily screen position)
    pos: Pos2,

    /// Current force of the touch. A value in the interval [0.0 .. 1.0]
    ///
    /// Note that a value of 0.0 either indicates a very light touch, or it means that the device
    /// is not capable of measuring the touch force.
    force: Option<f32>,
}

impl TouchState {
    pub fn new(device_id: TouchDeviceId) -> Self {
        Self {
            device_id,
            active_touches: Default::default(),
            gesture_state: None,
        }
    }

    pub fn begin_pass(&mut self, time: f64, new: &RawInput, pointer_pos: Option<Pos2>) {
        let mut added_or_removed_touches = false;
        for event in &new.events {
            match *event {
                Event::Touch {
                    device_id,
                    id,
                    phase,
                    pos,
                    force,
                } if device_id == self.device_id => match phase {
                    TouchPhase::Start => {
                        self.active_touches.insert(id, ActiveTouch { pos, force });
                        added_or_removed_touches = true;
                    }
                    TouchPhase::Move => {
                        if let Some(touch) = self.active_touches.get_mut(&id) {
                            touch.pos = pos;
                            touch.force = force;
                        }
                    }
                    TouchPhase::End | TouchPhase::Cancel => {
                        self.active_touches.remove(&id);
                        added_or_removed_touches = true;
                    }
                },
                _ => (),
            }
        }

        // This needs to be called each frame, even if there are no new touch events.
        // Otherwise, we would send the same old delta information multiple times:
        self.update_gesture(time, pointer_pos);

        if added_or_removed_touches {
            // Adding or removing fingers makes the average values "jump". We better forget
            // about the previous values, and don't create delta information for this frame:
            if let Some(state) = &mut self.gesture_state {
                state.previous = None;
            }
        }
    }

    /// Are there currently any fingers touching the surface?
    pub fn any_touches(&self) -> bool {
        !self.active_touches.is_empty()
    }

    /// Returns the active `(device_id, touch_id)` pairs on this touch device.
    pub fn active_touch_ids(&self) -> impl Iterator<Item = (TouchDeviceId, TouchId)> + '_ {
        let device_id = self.device_id;
        self.active_touches
            .keys()
            .copied()
            .map(move |id| (device_id, id))
    }

    pub fn info(&self) -> Option<MultiTouchInfo> {
        self.gesture_state.as_ref().map(|state| {
            // state.previous can be `None` when the number of simultaneous touches has just
            // changed. In this case, we take `current` as `previous`, pretending that there
            // was no change for the current frame.
            let state_previous = state.previous.unwrap_or(state.current);

            let zoom_delta =
                safe_zoom_ratio(state.current.avg_distance, state_previous.avg_distance);

            let zoom_delta_2d = match state.pinch_type {
                PinchType::Horizontal => Vec2::new(
                    safe_zoom_ratio(
                        state.current.avg_abs_distance2.x,
                        state_previous.avg_abs_distance2.x,
                    ),
                    1.0,
                ),
                PinchType::Vertical => Vec2::new(
                    1.0,
                    safe_zoom_ratio(
                        state.current.avg_abs_distance2.y,
                        state_previous.avg_abs_distance2.y,
                    ),
                ),
                PinchType::Proportional => Vec2::splat(zoom_delta),
            };

            let rotation_delta = if state.current.avg_distance > f32::EPSILON
                && state_previous.avg_distance > f32::EPSILON
            {
                normalized_angle(state.current.heading - state_previous.heading)
            } else {
                0.0
            };

            let center_pos = state.current.avg_pos;

            MultiTouchInfo {
                start_time: state.start_time,
                start_pos: state.start_pointer_pos,
                num_touches: self.active_touches.len(),
                zoom_delta,
                zoom_delta_2d,
                rotation_delta,
                translation_delta: state.current.avg_pos - state_previous.avg_pos,
                force: state.current.avg_force,
                center_pos,
            }
        })
    }

    fn update_gesture(&mut self, time: f64, pointer_pos: Option<Pos2>) {
        if let Some(dyn_state) = self.calc_dynamic_state() {
            if let Some(state) = &mut self.gesture_state {
                // updating an ongoing gesture
                state.previous = Some(state.current);
                state.current = dyn_state;
            } else {
                // starting a new gesture
                self.gesture_state = Some(GestureState {
                    start_time: time,
                    start_pointer_pos: pointer_pos.unwrap_or(dyn_state.avg_pos),
                    pinch_type: PinchType::classify(&self.active_touches),
                    previous: None,
                    current: dyn_state,
                });
            }
        } else {
            // the end of a gesture (if there is any)
            self.gesture_state = None;
        }
    }

    /// `None` if less than two fingers
    fn calc_dynamic_state(&self) -> Option<DynGestureState> {
        let num_touches = self.active_touches.len();
        if num_touches < 2 {
            None
        } else {
            let mut state = DynGestureState {
                avg_distance: 0.0,
                avg_abs_distance2: Vec2::ZERO,
                avg_pos: Pos2::ZERO,
                avg_force: 0.0,
                heading: 0.0,
            };
            let num_touches_recip = 1. / num_touches as f32;

            // first pass: calculate force and center of touch positions:
            for touch in self.active_touches.values() {
                state.avg_force += touch.force.unwrap_or(0.0);
                state.avg_pos.x += touch.pos.x;
                state.avg_pos.y += touch.pos.y;
            }
            state.avg_force *= num_touches_recip;
            state.avg_pos.x *= num_touches_recip;
            state.avg_pos.y *= num_touches_recip;

            // second pass: calculate distances from center:
            for touch in self.active_touches.values() {
                state.avg_distance += state.avg_pos.distance(touch.pos);
                state.avg_abs_distance2.x += (state.avg_pos.x - touch.pos.x).abs();
                state.avg_abs_distance2.y += (state.avg_pos.y - touch.pos.y).abs();
            }
            state.avg_distance *= num_touches_recip;
            state.avg_abs_distance2 *= num_touches_recip;

            // Calculate the direction from the first touch to the center position.
            // This is not the perfect way of calculating the direction if more than two fingers
            // are involved, but as long as all fingers rotate more or less at the same angular
            // velocity, the shortcomings of this method will not be noticed. One can see the
            // issues though, when touching with three or more fingers, and moving only one of them
            // (it takes two hands to do this in a controlled manner). A better technique would be
            // to store the current and previous directions (with reference to the center) for each
            // touch individually, and then calculate the average of all individual changes in
            // direction. But this approach cannot be implemented locally in this method, making
            // everything a bit more complicated.
            #[expect(clippy::unwrap_used)] // guarded against already
            let first_touch = self.active_touches.values().next().unwrap();
            state.heading = (state.avg_pos - first_touch.pos).angle();

            Some(state)
        }
    }
}

impl TouchState {
    pub fn ui(&self, ui: &mut crate::Ui) {
        ui.label(format!("{self:?}"));
    }
}

impl Debug for TouchState {
    // This outputs less clutter than `#[derive(Debug)]`:
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (id, touch) in &self.active_touches {
            f.write_fmt(format_args!("#{id:?}: {touch:#?}\n"))?;
        }
        f.write_fmt(format_args!("gesture: {:#?}\n", self.gesture_state))?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
enum PinchType {
    Horizontal,
    Vertical,
    Proportional,
}

impl PinchType {
    fn classify(touches: &BTreeMap<TouchId, ActiveTouch>) -> Self {
        #![expect(clippy::unwrap_used)]

        // For non-proportional 2d zooming:
        // If the user is pinching with two fingers that have roughly the same Y coord,
        // then the Y zoom is unstable and should be 1.
        // Similarly, if the fingers are directly above/below each other,
        // we should only zoom on the Y axis.
        // If the fingers are roughly on a diagonal, we revert to the proportional zooming.
        if touches.len() == 2 {
            let mut touches = touches.values();
            let t0 = touches.next().unwrap().pos;
            let t1 = touches.next().unwrap().pos;

            let dx = (t0.x - t1.x).abs();
            let dy = (t0.y - t1.y).abs();

            if dx > 3.0 * dy {
                Self::Horizontal
            } else if dy > 3.0 * dx {
                Self::Vertical
            } else {
                Self::Proportional
            }
        } else {
            Self::Proportional
        }
    }
}

fn safe_zoom_ratio(current: f32, previous: f32) -> f32 {
    if current > f32::EPSILON && previous > f32::EPSILON {
        let ratio = current / previous;
        if ratio.is_finite() { ratio } else { 1.0 }
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Context, Event, PointerButton, RawInput, TouchDeviceId, TouchId, TouchPhase,
        emath::{Pos2, Vec2, pos2, vec2},
    };

    fn touch_event(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch {
            device_id: TouchDeviceId(1),
            id: TouchId(id),
            phase,
            pos,
            force: None,
        }
    }

    fn run_frame(ctx: &Context, time: f64, events: Vec<Event>) -> Option<super::MultiTouchInfo> {
        let mut info = None;
        let output = ctx.run_ui(
            RawInput {
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                info = ui.input(|i| i.multi_touch());
            },
        );
        output.drop_without_applying_deltas();
        info
    }

    #[test]
    fn pinch_starts_when_interact_pos_is_none_and_after_pointer_gone() {
        let ctx = Context::default();

        // 1. Brand-new Context where no pointer event has ever arrived (`interact_pos == None`).
        assert_eq!(ctx.input(|i| i.pointer.interact_pos()), None);
        let start = run_frame(
            &ctx,
            0.0,
            vec![
                touch_event(0, TouchPhase::Start, pos2(100.0, 200.0)),
                touch_event(1, TouchPhase::Start, pos2(300.0, 200.0)),
            ],
        )
        .expect("2-finger gesture must start even when interact_pos is None");
        assert_eq!(start.num_touches, 2);
        assert_eq!(start.start_pos, pos2(200.0, 200.0));
        assert_eq!(start.center_pos, pos2(200.0, 200.0));
        assert_eq!(start.zoom_delta, 1.0);
        assert_eq!(start.translation_delta, Vec2::ZERO);

        let moved = run_frame(
            &ctx,
            0.016,
            vec![
                touch_event(0, TouchPhase::Move, pos2(50.0, 200.0)),
                touch_event(1, TouchPhase::Move, pos2(350.0, 200.0)),
            ],
        )
        .expect("ongoing pinch must produce MultiTouchInfo");
        assert!((moved.zoom_delta - 1.5).abs() < 1e-5);
        assert_eq!(moved.center_pos, pos2(200.0, 200.0));

        // End both touches and simulate `PointerGone` followed by an idle frame so `interact_pos` resets to `None`.
        run_frame(
            &ctx,
            0.032,
            vec![
                touch_event(0, TouchPhase::End, pos2(50.0, 200.0)),
                touch_event(1, TouchPhase::End, pos2(350.0, 200.0)),
                Event::PointerGone,
            ],
        );
        run_frame(&ctx, 0.048, vec![]);
        assert_eq!(ctx.input(|i| i.pointer.interact_pos()), None);

        // 2. Starting a new 2-finger pinch immediately after `PointerGone` must succeed on the very first gesture.
        let second_start = run_frame(
            &ctx,
            0.100,
            vec![
                touch_event(2, TouchPhase::Start, pos2(200.0, 300.0)),
                touch_event(3, TouchPhase::Start, pos2(400.0, 300.0)),
            ],
        )
        .expect("first pinch after PointerGone must start immediately");
        assert_eq!(second_start.start_pos, pos2(300.0, 300.0));
        assert_eq!(second_start.center_pos, pos2(300.0, 300.0));
        assert_eq!(second_start.zoom_delta, 1.0);
    }

    #[test]
    fn stationary_thumb_and_moving_index_finger_pinch() {
        let ctx = Context::default();

        // Thumb at (100, 200), index finger at (300, 200): midpoint (200, 200), avg_distance 100.
        let info0 = run_frame(
            &ctx,
            0.0,
            vec![
                touch_event(0, TouchPhase::Start, pos2(100.0, 200.0)),
                touch_event(1, TouchPhase::Start, pos2(300.0, 200.0)),
            ],
        )
        .unwrap();
        assert_eq!(info0.center_pos, pos2(200.0, 200.0));
        assert_eq!(info0.zoom_delta, 1.0);
        assert_eq!(info0.translation_delta, Vec2::ZERO);

        // Thumb stays stationary at (100, 200); index finger spreads to (500, 200):
        // new midpoint (300, 200), avg_distance 200 -> zoom_delta = 2.0, translation_delta = (+100, 0).
        let spread = run_frame(
            &ctx,
            0.016,
            vec![touch_event(1, TouchPhase::Move, pos2(500.0, 200.0))],
        )
        .unwrap();
        assert_eq!(spread.center_pos, pos2(300.0, 200.0));
        assert!((spread.zoom_delta - 2.0).abs() < 1e-5);
        assert_eq!(spread.translation_delta, vec2(100.0, 0.0));

        // Thumb stays stationary at (100, 200); index finger pinches back in to (200, 200):
        // new midpoint (150, 200), avg_distance 50 -> zoom_delta = 0.25, translation_delta = (-150, 0).
        let shrink = run_frame(
            &ctx,
            0.032,
            vec![touch_event(1, TouchPhase::Move, pos2(200.0, 200.0))],
        )
        .unwrap();
        assert_eq!(shrink.center_pos, pos2(150.0, 200.0));
        assert!((shrink.zoom_delta - 0.25).abs() < 1e-5);
        assert_eq!(shrink.translation_delta, vec2(-150.0, 0.0));
    }

    #[test]
    fn identical_touch_coordinates_never_produce_nan_inf_or_zero_zoom() {
        let ctx = Context::default();

        // Start with two touches at the exact same coordinates (avg_distance == 0.0).
        let start = run_frame(
            &ctx,
            0.0,
            vec![
                touch_event(0, TouchPhase::Start, pos2(150.0, 150.0)),
                touch_event(1, TouchPhase::Start, pos2(150.0, 150.0)),
            ],
        )
        .unwrap();
        assert_eq!(start.zoom_delta, 1.0);
        assert_eq!(start.zoom_delta_2d, Vec2::splat(1.0));
        assert_eq!(start.rotation_delta, 0.0);

        // Separate from identical coordinates to distinct vertical positions:
        // previous avg_distance was 0.0, so zoom_delta must remain finite (1.0), not INFINITY, and no rotation snap.
        let separated = run_frame(
            &ctx,
            0.016,
            vec![
                touch_event(0, TouchPhase::Move, pos2(150.0, 100.0)),
                touch_event(1, TouchPhase::Move, pos2(150.0, 200.0)),
            ],
        )
        .unwrap();
        assert_eq!(separated.zoom_delta, 1.0);
        assert_eq!(separated.zoom_delta_2d, Vec2::splat(1.0));
        assert_eq!(separated.rotation_delta, 0.0);

        // Normal spread now computes real 2.0x zoom.
        let spread = run_frame(
            &ctx,
            0.032,
            vec![
                touch_event(0, TouchPhase::Move, pos2(150.0, 50.0)),
                touch_event(1, TouchPhase::Move, pos2(150.0, 250.0)),
            ],
        )
        .unwrap();
        assert!((spread.zoom_delta - 2.0).abs() < 1e-5);

        // Collapsing back to identical coordinates must return 1.0 rather than 0.0 or NaN.
        let collapsed = run_frame(
            &ctx,
            0.048,
            vec![
                touch_event(0, TouchPhase::Move, pos2(150.0, 150.0)),
                touch_event(1, TouchPhase::Move, pos2(150.0, 150.0)),
            ],
        )
        .unwrap();
        assert_eq!(collapsed.zoom_delta, 1.0);
        assert_eq!(collapsed.zoom_delta_2d, Vec2::splat(1.0));
        assert_eq!(collapsed.rotation_delta, 0.0);
    }

    #[test]
    fn multi_pass_discard_delivers_touch_deltas_once_and_resets_on_idle_frame() {
        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());

        run_frame(
            &ctx,
            0.0,
            vec![
                touch_event(0, TouchPhase::Start, pos2(100.0, 200.0)),
                touch_event(1, TouchPhase::Start, pos2(300.0, 200.0)),
            ],
        );

        // Run a frame where pass 0 applies zoom/pan and then requests a layout discard rerun.
        let mut accumulated_zoom = 1.0_f32;
        let mut accumulated_pan = Vec2::ZERO;
        let mut pass_infos = Vec::new();
        let output = ctx.run_ui(
            RawInput {
                time: Some(0.016),
                events: vec![touch_event(1, TouchPhase::Move, pos2(500.0, 200.0))],
                ..Default::default()
            },
            |ui| {
                let info = ui
                    .input(|i| i.multi_touch())
                    .expect("multi_touch remains active across both passes of the frame");
                accumulated_zoom *= info.zoom_delta;
                accumulated_pan += info.translation_delta;
                pass_infos.push(info);
                if ui.output(|o| o.num_completed_passes) == 0 {
                    ui.request_discard("layout sizing rerun");
                }
            },
        );
        assert_eq!(output.platform_output.num_completed_passes, 2);
        output.drop_without_applying_deltas();

        assert_eq!(pass_infos.len(), 2);
        assert!((pass_infos[0].zoom_delta - 2.0).abs() < 1e-5);
        assert_eq!(pass_infos[0].translation_delta, vec2(100.0, 0.0));
        assert_eq!(pass_infos[1].zoom_delta, 1.0);
        assert_eq!(pass_infos[1].translation_delta, Vec2::ZERO);
        assert_eq!(pass_infos[1].center_pos, pos2(300.0, 200.0));
        assert!((accumulated_zoom - 2.0).abs() < 1e-5);
        assert_eq!(accumulated_pan, vec2(100.0, 0.0));

        // Next idle frame with fingers resting must also report (1.0, ZERO).
        let idle = run_frame(&ctx, 0.032, vec![]).unwrap();
        assert_eq!(idle.zoom_delta, 1.0);
        assert_eq!(idle.translation_delta, Vec2::ZERO);
    }

    #[test]
    fn multi_touch_suppresses_emulated_primary_click_while_single_tap_clicks() {
        let ctx = Context::default();
        let btn_pos = pos2(80.0, 40.0);
        let rect = crate::Rect::from_center_size(btn_pos, vec2(100.0, 40.0));

        // Initial layout pass so the button rect is registered in `prev_pass.widgets` for hit-testing.
        ctx.run_ui(RawInput::default(), |ui| {
            let _ = ui.put(rect, crate::Button::new("Tap me"));
        })
        .drop_without_applying_deltas();

        // 1. Single-finger tap on a button MUST click normally.
        let mut clicked = false;
        let out = ctx.run_ui(
            RawInput {
                time: Some(0.0),
                events: vec![
                    touch_event(0, TouchPhase::Start, btn_pos),
                    Event::PointerMoved(btn_pos),
                    Event::PointerButton {
                        pos: btn_pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ],
                ..Default::default()
            },
            |ui| {
                clicked = ui.put(rect, crate::Button::new("Tap me")).clicked();
            },
        );
        out.drop_without_applying_deltas();
        assert!(!clicked);

        let out = ctx.run_ui(
            RawInput {
                time: Some(0.020),
                events: vec![
                    touch_event(0, TouchPhase::End, btn_pos),
                    Event::PointerButton {
                        pos: btn_pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    },
                    Event::PointerGone,
                ],
                ..Default::default()
            },
            |ui| {
                clicked = ui.put(rect, crate::Button::new("Tap me")).clicked();
            },
        );
        out.drop_without_applying_deltas();
        assert!(clicked, "single-finger tap must still click");

        // 2. Starting a 2-finger pinch on the same button (Finger 0 down -> Finger 1 down + Finger 0 emulated primary release)
        // must release primary_down WITHOUT firing a click!
        let out = ctx.run_ui(
            RawInput {
                time: Some(1.0),
                events: vec![
                    touch_event(10, TouchPhase::Start, btn_pos),
                    Event::PointerMoved(btn_pos),
                    Event::PointerButton {
                        pos: btn_pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ],
                ..Default::default()
            },
            |ui| {
                let rect = crate::Rect::from_center_size(btn_pos, vec2(100.0, 40.0));
                clicked = ui.put(rect, crate::Button::new("Tap me")).clicked();
            },
        );
        out.drop_without_applying_deltas();
        assert!(!clicked);
        assert!(ctx.input(|i| i.pointer.primary_down()));

        let second_finger = pos2(280.0, 40.0);
        let centroid = pos2(180.0, 40.0);
        let out = ctx.run_ui(
            RawInput {
                time: Some(1.020),
                events: vec![
                    touch_event(11, TouchPhase::Start, second_finger),
                    Event::PointerButton {
                        pos: btn_pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    },
                    Event::PointerMoved(centroid),
                ],
                ..Default::default()
            },
            |ui| {
                let rect = crate::Rect::from_center_size(btn_pos, vec2(100.0, 40.0));
                clicked = ui.put(rect, crate::Button::new("Tap me")).clicked();
            },
        );
        out.drop_without_applying_deltas();
        assert!(
            !clicked,
            "2-finger pinch start must not click the button under finger 0"
        );
        assert!(!ctx.input(|i| i.pointer.primary_down()));
        assert!(!ctx.input(|i| i.pointer.primary_clicked()));
        assert_eq!(
            ctx.input(|i| i.multi_touch().map(|m| m.start_pos)),
            Some(centroid),
            "TouchState::begin_pass must see the current pass's updated pointer.interact_pos"
        );
    }
}

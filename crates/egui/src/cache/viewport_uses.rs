use smallvec::SmallVec;

use crate::{ViewportId, ViewportIdSet};

/// Which viewports use a cached value.
///
/// Each viewport runs its own passes, so a value one viewport did not use in its last pass
/// may still be shown by another. A cache that holds one of these for each value can evict
/// the value once [`Self::is_empty`] returns `true`.
///
/// ```
/// # use egui::{ViewportId, ViewportIdSet, cache::ViewportUses};
/// let floating = ViewportId::from_hash_of("floating");
/// let live = ViewportIdSet::from_iter([ViewportId::ROOT, floating]);
///
/// let mut uses = ViewportUses::default();
/// uses.mark(floating);
///
/// // The root viewport does not use the value, but the floating one does:
/// uses.end_pass(ViewportId::ROOT, &live);
/// uses.end_pass(floating, &live);
/// assert!(!uses.is_empty());
///
/// // The floating viewport runs a pass without using the value:
/// uses.end_pass(floating, &live);
/// assert!(uses.is_empty());
/// ```
#[derive(Clone, Debug, Default)]
pub struct ViewportUses {
    /// Each viewport that used the value in its current or latest pass,
    /// and whether it has done so since its last pass ended.
    uses: SmallVec<[(ViewportId, bool); 1]>,
}

impl ViewportUses {
    /// The given viewport uses the value in its current pass.
    pub fn mark(&mut self, viewport_id: ViewportId) {
        if let Some((_, used)) = self.uses.iter_mut().find(|(id, _)| *id == viewport_id) {
            *used = true;
        } else {
            self.uses.push((viewport_id, true));
        }
    }

    /// The given viewport has just ended a pass.
    ///
    /// Drops the mark of that viewport if it did not use the value during the pass,
    /// and the marks of all viewports that are not in `live_viewports`.
    pub fn end_pass(&mut self, ended_viewport: ViewportId, live_viewports: &ViewportIdSet) {
        self.uses.retain_mut(|(id, used)| {
            live_viewports.contains(id) && (*id != ended_viewport || core::mem::take(used))
        });
    }

    /// Use this instead of [`Self::end_pass`] when the cache is not told which viewport ended a pass.
    ///
    /// Drops the mark of each viewport that did not use the value since the last call.
    /// Both methods reset the same record of use, so a cache should call only one of them.
    pub fn end_all_passes(&mut self) {
        self.uses.retain_mut(|(_, used)| core::mem::take(used));
    }

    /// Returns `true` if no viewport uses the value.
    pub fn is_empty(&self) -> bool {
        self.uses.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_of_a_closed_viewport_is_dropped() {
        let floating = ViewportId::from_hash_of("floating");
        let mut uses = ViewportUses::default();
        uses.mark(floating);
        uses.end_pass(
            ViewportId::ROOT,
            &ViewportIdSet::from_iter([ViewportId::ROOT]),
        );
        assert!(uses.is_empty());
    }

    #[test]
    fn ending_all_passes_drops_only_marks_not_renewed() {
        let mut uses = ViewportUses::default();
        uses.mark(ViewportId::ROOT);
        uses.end_all_passes();
        assert!(!uses.is_empty());
        uses.end_all_passes();
        assert!(uses.is_empty());
    }
}

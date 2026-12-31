use crate::{ViewportId, ViewportIdSet};

/// A cache, storing some value for some length of time.
#[expect(clippy::len_without_is_empty)]
pub trait CacheTrait: 'static + Send + Sync + core::any::Any {
    /// Call once per frame to evict cache.
    fn update(&mut self);

    /// The viewport that uses the cache until the next call.
    ///
    /// [`super::CacheStorage::cache`] calls this each time it hands out the cache.
    /// The default implementation does nothing.
    fn set_viewport_id(&mut self, viewport_id: ViewportId) {
        let _ = viewport_id;
    }

    /// Called when `ended_viewport` has ended a pass.
    ///
    /// Each viewport runs its own passes, so a value that `ended_viewport` did not use
    /// may still be used by one of the other `live_viewports`.
    /// [`super::ViewportUses`] keeps track of that.
    ///
    /// The default implementation calls [`Self::update`].
    fn end_viewport_pass(&mut self, ended_viewport: ViewportId, live_viewports: &ViewportIdSet) {
        let _ = (ended_viewport, live_viewports);
        self.update();
    }

    /// Number of values currently in the cache.
    fn len(&self) -> usize;
}

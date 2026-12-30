use core::hash::Hash;

use super::{CacheTrait, ViewportUses};
use crate::{ViewportId, ViewportIdSet};

/// Stores a key:value pair for the duration of this frame and the next.
///
/// In [`crate::Memory::caches`], a value is kept until every viewport that published it
/// has run a pass without publishing it, or has closed.
pub struct FramePublisher<Key: Eq + Hash, Value> {
    viewport_id: ViewportId,
    cache: ahash::HashMap<Key, (ViewportUses, Value)>,
}

impl<Key: Eq + Hash, Value> Default for FramePublisher<Key, Value> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Key: Eq + Hash, Value> FramePublisher<Key, Value> {
    /// Create an empty publisher.
    pub fn new() -> Self {
        Self {
            viewport_id: ViewportId::ROOT,
            cache: Default::default(),
        }
    }

    /// Publish the value for the current viewport, replacing any value for this key.
    ///
    /// Other viewports' uses of the key are kept.
    pub fn set(&mut self, key: Key, value: Value) {
        // A value that replaces another one keeps the uses of the other viewports.
        let mut uses = self
            .cache
            .remove(&key)
            .map(|(uses, _)| uses)
            .unwrap_or_default();
        uses.mark(self.viewport_id);
        self.cache.insert(key, (uses, value));
    }

    /// Get the published value while it is still cached.
    ///
    /// Use [`Self::set`] to renew it for the current viewport.
    pub fn get(&self, key: &Key) -> Option<&Value> {
        self.cache.get(key).map(|(_, value)| value)
    }

    /// Call once per frame for a standalone cache.
    /// Keeps entries published since the last call.
    /// egui handles eviction for caches in [`crate::Memory::caches`].
    pub fn evict_cache(&mut self) {
        self.cache.retain(|_key, (uses, _)| {
            uses.end_all_passes();
            !uses.is_empty() // only keep those that were published this frame
        });
    }
}

impl<Key, Value> CacheTrait for FramePublisher<Key, Value>
where
    Key: 'static + Eq + Hash + Send + Sync,
    Value: 'static + Send + Sync,
{
    fn update(&mut self) {
        self.evict_cache();
    }

    fn set_viewport_id(&mut self, viewport_id: ViewportId) {
        self.viewport_id = viewport_id;
    }

    fn end_viewport_pass(&mut self, ended_viewport: ViewportId, live_viewports: &ViewportIdSet) {
        self.cache.retain(|_key, (uses, _)| {
            uses.end_pass(ended_viewport, live_viewports);
            !uses.is_empty()
        });
    }

    fn len(&self) -> usize {
        self.cache.len()
    }
}

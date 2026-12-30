use super::{CacheTrait, ViewportUses};
use crate::{ViewportId, ViewportIdSet};

/// Something that does an expensive computation that we want to cache
/// to save us from recomputing it each frame.
pub trait ComputerMut<Key, Value>: 'static + Send + Sync {
    fn compute(&mut self, key: Key) -> Value;
}

/// Caches the results of a computation for one frame.
/// If it is still used next frame, it is not recomputed.
/// If it is not used next frame, it is evicted from the cache to save memory.
///
/// In [`crate::Memory::caches`], a result is kept until every viewport that used it
/// has run a pass without using it, or has closed.
pub struct FrameCache<Value, Computer> {
    viewport_id: ViewportId,
    computer: Computer,
    cache: nohash_hasher::IntMap<u64, (ViewportUses, Value)>,
}

impl<Value, Computer> Default for FrameCache<Value, Computer>
where
    Computer: Default,
{
    fn default() -> Self {
        Self::new(Computer::default())
    }
}

impl<Value, Computer> FrameCache<Value, Computer> {
    /// Create an empty cache with the given computer.
    pub fn new(computer: Computer) -> Self {
        Self {
            viewport_id: ViewportId::ROOT,
            computer,
            cache: Default::default(),
        }
    }

    /// Call once per frame for a standalone cache.
    /// Keeps entries used since the last call.
    /// egui handles eviction for caches in [`crate::Memory::caches`].
    pub fn evict_cache(&mut self) {
        self.cache.retain(|_key, (uses, _)| {
            uses.end_all_passes();
            !uses.is_empty() // only keep those that were used this frame
        });
    }
}

impl<Value, Computer> FrameCache<Value, Computer> {
    /// Get the cached value or compute and store it on a miss.
    ///
    /// Marks the key as used by the current viewport.
    pub fn get<Key>(&mut self, key: Key) -> &Value
    where
        Key: Copy + core::hash::Hash,
        Computer: ComputerMut<Key, Value>,
    {
        let hash = crate::util::hash(key);

        let (uses, value) = self
            .cache
            .entry(hash)
            .or_insert_with(|| (ViewportUses::default(), self.computer.compute(key)));
        uses.mark(self.viewport_id);
        value
    }
}

impl<Value: 'static + Send + Sync, Computer: 'static + Send + Sync> CacheTrait
    for FrameCache<Value, Computer>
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

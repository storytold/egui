use super::CacheTrait;
use crate::{ViewportId, ViewportIdSet};

/// A typemap of many caches, all implemented with [`CacheTrait`].
///
/// You can access egui's caches via [`crate::Memory::caches`],
/// found with [`crate::Context::memory_mut`].
///
/// ```
/// use egui::cache::{CacheStorage, ComputerMut, FrameCache};
///
/// #[derive(Default)]
/// struct CharCounter {}
/// impl ComputerMut<&str, usize> for CharCounter {
///     fn compute(&mut self, s: &str) -> usize {
///         s.chars().count()
///     }
/// }
/// type CharCountCache<'a> = FrameCache<usize, CharCounter>;
///
/// # let mut cache_storage = CacheStorage::default();
/// let mut cache = cache_storage.cache::<CharCountCache<'_>>();
/// assert_eq!(*cache.get("hello"), 5);
/// ```
#[derive(Default)]
pub struct CacheStorage {
    /// The viewport that uses the caches now.
    viewport_id: ViewportId,

    caches: ahash::HashMap<core::any::TypeId, Box<dyn CacheTrait>>,
}

impl CacheStorage {
    /// Get the cache of this type, which all viewports share.
    ///
    /// What the caller uses in it counts as used by the viewport that runs its pass,
    /// or by [`ViewportId::ROOT`] for a storage that is not in [`crate::Memory::caches`].
    pub fn cache<Cache: CacheTrait + Default>(&mut self) -> &mut Cache {
        let cache = self
            .caches
            .entry(core::any::TypeId::of::<Cache>())
            .or_insert_with(|| Box::<Cache>::default());
        cache.set_viewport_id(self.viewport_id);

        #[expect(clippy::unwrap_used)]
        (cache.as_mut() as &mut dyn core::any::Any)
            .downcast_mut::<Cache>()
            .unwrap()
    }

    /// Total number of cached values
    fn num_values(&self) -> usize {
        self.caches.values().map(|cache| cache.len()).sum()
    }

    /// Call once per frame to evict cache.
    pub fn update(&mut self) {
        self.caches.retain(|_, cache| {
            cache.update();
            cache.len() > 0
        });
    }

    /// The given viewport uses the caches from now on.
    pub(crate) fn set_viewport_id(&mut self, viewport_id: ViewportId) {
        self.viewport_id = viewport_id;
    }

    /// Call when a viewport has ended a pass, to evict what no viewport uses.
    pub(crate) fn end_viewport_pass(
        &mut self,
        ended_viewport: ViewportId,
        live_viewports: &ViewportIdSet,
    ) {
        self.caches.retain(|_, cache| {
            cache.end_viewport_pass(ended_viewport, live_viewports);
            cache.len() > 0
        });
    }
}

impl Clone for CacheStorage {
    fn clone(&self) -> Self {
        // We return an empty cache that can be filled in again.
        Self {
            viewport_id: self.viewport_id,
            caches: Default::default(),
        }
    }
}

impl core::fmt::Debug for CacheStorage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "FrameCacheStorage[{} caches with {} elements]",
            self.caches.len(),
            self.num_values()
        )
    }
}

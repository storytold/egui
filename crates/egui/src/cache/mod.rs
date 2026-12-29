//! Caches for preventing the same value from being recomputed every frame.
//!
//! Computing the same thing each frame can be expensive,
//! so often you want to save the result from the previous frame and reuse it.
//!
//! You can access egui's caches via [`crate::Memory::caches`],
//! found with [`crate::Context::memory_mut`].
//! [`FrameCache`] keeps a result while any viewport calls [`FrameCache::get`] for its key.
//! [`FramePublisher`] keeps a value while any viewport publishes it with [`FramePublisher::set`].
//!
//! A custom [`CacheTrait`] that leaves [`CacheTrait::end_viewport_pass`] at its default
//! gets a call to [`CacheTrait::update`] after every pass of any viewport.

mod cache_storage;
mod cache_trait;
mod frame_cache;
mod frame_publisher;
mod viewport_uses;

pub use cache_storage::CacheStorage;
pub use cache_trait::CacheTrait;
pub use frame_cache::{ComputerMut, FrameCache};
pub use frame_publisher::FramePublisher;
pub use viewport_uses::ViewportUses;

use ecolor::Color32;
use emath::{Rect, remap_clamp};

use crate::{ColorImage, ImageDelta, TextOptions};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Rectu {
    /// inclusive
    min_x: usize,

    /// inclusive
    min_y: usize,

    /// exclusive
    max_x: usize,

    /// exclusive
    max_y: usize,
}

impl Rectu {
    const NOTHING: Self = Self {
        min_x: usize::MAX,
        min_y: usize::MAX,
        max_x: 0,
        max_y: 0,
    };
    const EVERYTHING: Self = Self {
        min_x: 0,
        min_y: 0,
        max_x: usize::MAX,
        max_y: usize::MAX,
    };
}

#[derive(Copy, Clone, Debug)]
struct PrerasterizedDisc {
    r: f32,
    uv: Rectu,
}

/// A pre-rasterized disc (filled circle), somewhere in the texture atlas.
#[derive(Copy, Clone, Debug)]
pub struct PreparedDisc {
    /// The radius of this disc in texels.
    pub r: f32,

    /// Width in texels.
    pub w: f32,

    /// Where in the texture atlas the disc is.
    /// Normalized in 0-1 range.
    pub uv: Rect,
}

/// Contains font data in an atlas, where each character occupied a small rectangle.
///
/// More characters can be added, possibly expanding the texture.
#[derive(Clone)]
pub struct TextureAtlas {
    image: ColorImage,

    /// What part of the image that is dirty
    dirty: Rectu,

    /// Used for when allocating new rectangles.
    cursor: (usize, usize),

    row_height: usize,

    /// The rows at the top with the white pixel and the discs, which are never reused.
    reserved_height: usize,

    /// Set when someone requested more space than was available.
    overflowed: bool,

    /// pre-rasterized discs of radii `2^i`, where `i` is the index.
    discs: Vec<PrerasterizedDisc>,

    /// Controls how to convert glyph coverage to alpha.
    options: TextOptions,
}

/// On some low-precision GPUs (my old iPad) characters get muddled up
/// if we don't add some empty pixels between the characters.
/// On modern high-precision GPUs this is not needed.
const PADDING: usize = 1;

impl TextureAtlas {
    pub fn new(size: [usize; 2], options: TextOptions) -> Self {
        assert!(size[0] >= 1024, "Tiny texture atlas");
        let mut atlas = Self {
            image: ColorImage::filled(size, Color32::TRANSPARENT),
            dirty: Rectu::EVERYTHING,
            cursor: (0, 0),
            row_height: 0,
            reserved_height: 0, // will be set below
            overflowed: false,
            discs: vec![], // will be filled in below
            options,
        };

        // Make the top left pixel fully white for `WHITE_UV`, i.e. painting something with solid color:
        let (pos, image) = atlas.allocate((1, 1));
        assert_eq!(
            pos,
            (0, 0),
            "Expected the first allocation to be at (0, 0), but was at {pos:?}"
        );
        image[pos] = Color32::WHITE;

        // Allocate a series of anti-aliased discs used to render small filled circles:
        // TODO(emilk): these circles can be packed A LOT better.
        // In fact, the whole texture atlas could be packed a lot better.
        // for r in [1, 2, 4, 8, 16, 32, 64] {
        //     let w = 2 * r + 3;
        //     let hw = w as i32 / 2;
        const LARGEST_CIRCLE_RADIUS: f32 = 8.0; // keep small so that the initial texture atlas is small
        for i in 0.. {
            let r = 2.0_f32.powf(i as f32 * 0.5 - 1.0);
            if r > LARGEST_CIRCLE_RADIUS {
                break;
            }
            let hw = (r + 0.5).ceil() as i32;
            let w = (2 * hw + 1) as usize;
            let ((x, y), image) = atlas.allocate((w, w));
            for dx in -hw..=hw {
                for dy in -hw..=hw {
                    let distance_to_center = ((dx * dx + dy * dy) as f32).sqrt();
                    let coverage =
                        remap_clamp(distance_to_center, (r - 0.5)..=(r + 0.5), 1.0..=0.0);
                    image[((x as i32 + hw + dx) as usize, (y as i32 + hw + dy) as usize)] = options
                        .color_transfer_function
                        .color_from_coverage(coverage);
                }
            }
            atlas.discs.push(PrerasterizedDisc {
                r,
                uv: Rectu {
                    min_x: x,
                    min_y: y,
                    max_x: x + w,
                    max_y: y + w,
                },
            });
        }
        atlas.reserved_height = atlas.cursor.1 + atlas.row_height + PADDING;

        atlas
    }

    pub fn options(&self) -> &TextOptions {
        &self.options
    }

    pub fn size(&self) -> [usize; 2] {
        self.image.size
    }

    /// Returns the locations and sizes of pre-rasterized discs (filled circles) in this atlas.
    pub fn prepared_discs(&self) -> Vec<PreparedDisc> {
        let size = self.size();
        let inv_w = 1.0 / size[0] as f32;
        let inv_h = 1.0 / size[1] as f32;
        self.discs
            .iter()
            .map(|disc| {
                let r = disc.r;
                let Rectu {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                } = disc.uv;
                let w = max_x - min_x;
                let uv = Rect::from_min_max(
                    emath::pos2(min_x as f32 * inv_w, min_y as f32 * inv_h),
                    emath::pos2(max_x as f32 * inv_w, max_y as f32 * inv_h),
                );
                PreparedDisc { r, w: w as f32, uv }
            })
            .collect()
    }

    fn max_height(&self) -> usize {
        // the initial width is set to the max size
        self.image.height().max(self.image.width())
    }

    /// Is there room for a rectangle of this height below the white pixel and the discs?
    pub(crate) fn fits_height(&self, height: usize) -> bool {
        self.reserved_height.saturating_add(height) <= self.max_height()
    }

    /// When this get high, it might be time to clear and start over!
    pub fn fill_ratio(&self) -> f32 {
        if self.overflowed {
            1.0
        } else {
            (self.cursor.1 + self.row_height) as f32 / self.max_height() as f32
        }
    }

    /// The texture options suitable for a font texture
    #[inline]
    pub fn texture_options() -> crate::textures::TextureOptions {
        crate::textures::TextureOptions::LINEAR
    }

    /// The full font atlas image.
    #[inline]
    pub fn image(&self) -> &ColorImage {
        &self.image
    }

    /// Call to get the change to the image since last call.
    pub fn take_delta(&mut self) -> Option<ImageDelta> {
        let texture_options = Self::texture_options();

        let dirty = core::mem::replace(&mut self.dirty, Rectu::NOTHING);
        if dirty == Rectu::NOTHING {
            None
        } else if dirty == Rectu::EVERYTHING {
            Some(ImageDelta::full(self.image.clone(), texture_options))
        } else {
            let pos = [dirty.min_x, dirty.min_y];
            let size = [dirty.max_x - dirty.min_x, dirty.max_y - dirty.min_y];
            let region = self.image.region_by_pixels(pos, size);
            Some(ImageDelta::partial(pos, region, texture_options))
        }
    }

    /// Returns the coordinates of where the rect ended up,
    /// and invalidates the region.
    ///
    /// # Panics
    /// If the rect is wider than the atlas, or too high for the rows that are still free
    /// and for the rows below the white pixel and the discs.
    /// The atlas is then the same as before the call.
    pub fn allocate(&mut self, (w, h): (usize, usize)) -> ((usize, usize), &mut ColorImage) {
        assert!(
            w <= self.image.width(),
            "Tried to allocate a {} wide glyph in a {} wide texture atlas",
            w,
            self.image.width()
        );
        let (cursor, row_height) = if self.cursor.0 + w > self.image.width() {
            // New row:
            ((0, self.cursor.1 + self.row_height + PADDING), h)
        } else {
            (self.cursor, self.row_height.max(h))
        };
        let required_height = cursor.1.saturating_add(row_height);

        let max_height = self.max_height();
        if required_height > max_height {
            // This is a bad place to be - we need to start reusing space :/

            assert!(
                self.fits_height(h),
                "Tried to allocate a {h} high glyph in a texture atlas with {} rows for glyphs",
                max_height.saturating_sub(self.reserved_height)
            );
            log::warn!("epaint texture atlas overflowed!");

            // Restart a bit down - the top of the atlas has too many important things in it.
            // A high rectangle starts further up, so that it ends inside the atlas.
            let y = (self.image.height() / 3)
                .min(max_height.saturating_sub(h))
                .max(self.reserved_height);
            self.cursor = (0, y);
            self.row_height = h;
            self.overflowed = true; // this will signal the user that we need to recreate the texture atlas next frame.
            if self.image.grow_to_min_height(y + h, max_height) {
                self.dirty = Rectu::EVERYTHING;
            }
        } else {
            self.cursor = cursor;
            self.row_height = row_height;
            if self.image.grow_to_min_height(required_height, max_height) {
                self.dirty = Rectu::EVERYTHING;
            }
        }

        let pos = self.cursor;
        self.cursor.0 += w + PADDING;

        self.dirty.min_x = self.dirty.min_x.min(pos.0);
        self.dirty.min_y = self.dirty.min_y.min(pos.1);
        self.dirty.max_x = self.dirty.max_x.max(pos.0 + w);
        self.dirty.max_y = self.dirty.max_y.max(pos.1 + h);

        (pos, &mut self.image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The image never gets higher than it is wide, which is the largest texture side,
    /// also when that is no power of two or when a rectangle ends exactly there.
    #[test]
    fn atlas_grows_up_to_its_width() {
        for width in [1024, 1500, 2048] {
            let mut atlas = TextureAtlas::new([width, 32], TextOptions::default());
            let free = width - atlas.reserved_height;
            let first = free / 2;
            atlas.allocate((width, first));
            atlas.allocate((width, free - first - PADDING));
            assert!(!atlas.overflowed, "width {width}");
            assert_eq!(atlas.size(), [width, width]);
        }
    }

    /// A full atlas starts over, and a high rectangle still ends up inside the image
    /// and below the white pixel and the discs.
    #[test]
    fn high_rectangles_fit_when_the_atlas_starts_over() {
        let new_atlas = || TextureAtlas::new([1024, 32], TextOptions::default());
        let highest = 1024 - new_atlas().reserved_height;
        assert!(new_atlas().fits_height(highest));
        assert!(!new_atlas().fits_height(highest + 1));

        for height in [300, 700, highest] {
            let mut atlas = new_atlas();
            for i in 0..5 {
                // Too wide for the free space next to the discs:
                let ((x, y), image) = atlas.allocate((1000, height));
                assert!(
                    x + 1000 <= image.width() && y + height <= image.height(),
                    "rectangle {i} of height {height} is at {x}, {y} in {:?}",
                    image.size
                );
                assert!(image.height() <= 1024, "height {height}");
                assert!(atlas.reserved_height <= y, "height {height}");
            }
            assert!(atlas.overflowed, "height {height}");
        }
    }

    /// A rectangle that has no place in the largest atlas does not make the image higher than that.
    #[test]
    #[should_panic(expected = "Tried to allocate a 1024 high glyph")]
    fn a_rectangle_without_a_place_is_refused() {
        // Too wide for the free space next to the discs:
        TextureAtlas::new([1024, 32], TextOptions::default()).allocate((1024, 1024));
    }

    /// After the atlas refused a rectangle, the next one still fits beside the one before.
    #[test]
    fn a_refused_rectangle_takes_no_space() {
        // The narrow ones have room beside the first rectangle, the wide ones need a new row:
        for (width, height) in [
            (1024, 1024),
            (1024, usize::MAX),
            (400, 1025),
            (400, usize::MAX),
        ] {
            let mut atlas = TextureAtlas::new([1024, 32], TextOptions::default());
            let ((first_x, first_y), _) = atlas.allocate((400, 700));
            // In a thread of its own, so that the test goes on after the panic:
            let refused = std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .name("refused rectangle".to_owned())
                    .spawn_scoped(scope, || {
                        atlas.allocate((width, height));
                    })
                    .expect("the thread starts")
                    .join()
            });
            let message = refused.expect_err("the rectangle has no place");
            let message = message.downcast_ref::<String>().expect("a text");
            assert!(
                message.starts_with(&format!("Tried to allocate a {height} high glyph")),
                "{message}"
            );

            let (pos, _) = atlas.allocate((400, 400));
            assert_eq!(
                pos,
                (first_x + 400 + PADDING, first_y),
                "{width} x {height}"
            );
            assert!(!atlas.overflowed, "{width} x {height}");
        }
    }
}

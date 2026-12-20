//! Lossless browser storage for the existing font files; no outlines or glyphs are changed.

use std::io::Read as _;

include!(concat!(env!("OUT_DIR"), "/compressed_fonts.rs"));

pub(super) fn decode((bytes, len): (&[u8], usize)) -> Option<Vec<u8>> {
    if len == 0 || len > 4 * 1024 * 1024 {
        return None;
    }
    let mut decoded = Vec::new();
    decoded.try_reserve_exact(len).ok()?;
    brotli_decompressor::Decompressor::new(bytes, 4096)
        .take(len as u64 + 1)
        .read_to_end(&mut decoded)
        .ok()?;
    (decoded.len() == len).then_some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_fonts_preserve_every_original_byte() {
        let fonts = [
            (HACK_REGULAR, crate::HACK_REGULAR),
            (UBUNTU_LIGHT, crate::UBUNTU_LIGHT),
            (EGUI_ICONS, crate::EGUI_ICONS),
            #[cfg(feature = "monochrome_emoji_fonts")]
            (NOTO_EMOJI_REGULAR, crate::NOTO_EMOJI_REGULAR),
            #[cfg(feature = "monochrome_emoji_fonts")]
            (EMOJI_ICON, crate::EMOJI_ICON),
        ];
        for (packed, original) in fonts {
            assert_eq!(
                decode(packed).expect("build-generated font decodes"),
                original
            );
            assert!(packed.0.len() < original.len());
        }
    }

    #[test]
    fn damaged_or_unbounded_fonts_are_rejected() {
        assert!(decode((b"invalid font stream", HACK_REGULAR.1)).is_none());
        assert!(decode((&HACK_REGULAR.0[..HACK_REGULAR.0.len() / 2], HACK_REGULAR.1)).is_none());
        for len in [0, HACK_REGULAR.1 - 1, HACK_REGULAR.1 + 1, usize::MAX] {
            assert!(decode((HACK_REGULAR.0, len)).is_none());
        }
    }
}

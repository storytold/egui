use core::fmt::Write as _;
use std::{io::Write as _, path::PathBuf};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is missing")?);
    let mut declarations = String::new();
    for (name, file, emoji) in [
        ("HACK_REGULAR", "Hack-Regular.ttf", false),
        ("UBUNTU_LIGHT", "Ubuntu-Light.ttf", false),
        ("EGUI_ICONS", "egui-icons.ttf", false),
        ("NOTO_EMOJI_REGULAR", "NotoEmoji-Regular.ttf", true),
        ("EMOJI_ICON", "emoji-icon-font.ttf", true),
    ] {
        let path = format!("fonts/{file}");
        println!("cargo:rerun-if-changed={path}");
        let bytes = std::fs::read(path)?;
        if bytes.is_empty() || bytes.len() > 4 * 1024 * 1024 {
            return Err(format!("{file} exceeds the embedded font size bound").into());
        }
        let mut packed = Vec::new();
        {
            let mut writer = brotli::CompressorWriter::new(&mut packed, 4096, 11, 22);
            writer.write_all(&bytes)?;
        }
        std::fs::write(out.join(format!("{file}.br")), packed)?;
        if emoji {
            declarations.push_str("#[cfg(feature = \"monochrome_emoji_fonts\")]\n");
        }
        writeln!(
            declarations,
            "pub(super) const {name}: (&[u8], usize) = (include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{file}.br\")), {});",
            bytes.len()
        )?;
    }
    std::fs::write(out.join("compressed_fonts.rs"), declarations)?;
    Ok(())
}

use flate2::read::GzDecoder;
use once_cell::sync::Lazy;
use resvg::usvg::{fontdb, ImageHrefResolver, Options};
use std::{
    io::{self, Read},
    path::Path,
    sync::Arc,
};

pub const MAX_SVG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_EMBEDDED_SVG_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

static SVG_FONT_DB: Lazy<Arc<fontdb::Database>> = Lazy::new(|| {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

fn safe_image_href_resolver() -> ImageHrefResolver<'static> {
    let default_data = ImageHrefResolver::default_data_resolver();
    ImageHrefResolver {
        resolve_data: Box::new(move |mime, data, opts| {
            if data.len() > MAX_EMBEDDED_SVG_IMAGE_BYTES || data.starts_with(&GZIP_MAGIC) {
                return None;
            }
            default_data(mime, data, opts)
        }),
        // Never resolve filesystem or external string hrefs from untrusted SVG files.
        resolve_string: Box::new(|_, _| None),
    }
}

#[cfg(test)]
pub fn usvg_options_for_path(_path: &Path) -> Options<'static> {
    options_with_fonts(SVG_FONT_DB.clone())
}

/// Loading the system fonts takes far longer than rendering an icon, so only files that can
/// contain text pay for it, directly or in an embedded SVG image.
pub fn usvg_options_for_data(data: &[u8]) -> Options<'static> {
    let mentions = |word: &[u8]| data.windows(word.len()).any(|window| window == word);
    options_with_fonts(if mentions(b"text") || mentions(b"image/svg") {
        SVG_FONT_DB.clone()
    } else {
        Arc::default()
    })
}

fn options_with_fonts(fontdb: Arc<fontdb::Database>) -> Options<'static> {
    Options {
        resources_dir: None,
        fontdb,
        image_href_resolver: safe_image_href_resolver(),
        ..Options::default()
    }
}

/// Read an SVG or gzipped SVGZ regular file with strict size limits so crafted
/// files cannot read special devices/symlinks or trigger unbounded SVGZ expansion.
pub fn read_svg_bytes(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = crate::fs_utils::open_regular_file_nofollow(path)?;
    let cap = max_bytes.saturating_add(1);
    let mut raw = Vec::new();
    file.take(cap).read_to_end(&mut raw)?;
    if raw.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("SVG file exceeds maximum allowed size ({max_bytes} bytes)"),
        ));
    }

    if raw.starts_with(&GZIP_MAGIC) {
        let mut decoded = Vec::new();
        GzDecoder::new(raw.as_slice())
            .take(cap)
            .read_to_end(&mut decoded)?;
        if decoded.len() as u64 > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Compressed SVG exceeds maximum allowed size ({max_bytes} bytes)"),
            ));
        }
        if decoded.starts_with(&GZIP_MAGIC) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Nested compressed SVG is not supported",
            ));
        }
        return Ok(decoded);
    }

    Ok(raw)
}

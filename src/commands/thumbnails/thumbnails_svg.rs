use super::{control::Control, error::ThumbnailResult, render_in_helper};
use crate::render_helper::{Job, ThumbnailJob};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::Tree;
use std::path::Path;

pub fn render_svg_thumbnail(
    path: &Path,
    cache_path: &Path,
    max_dim: u32,
    control: &Control,
) -> ThumbnailResult<(u32, u32)> {
    let job = ThumbnailJob::new(path, cache_path, max_dim, None);
    render_in_helper(Job::SvgThumbnail(job), control)
}

/// Runs in the helper process.
pub(crate) fn draw_svg_thumbnail(
    path: &Path,
    cache_path: &Path,
    max_dim: u32,
) -> Result<(u32, u32), String> {
    let data = crate::svg_options::read_svg_bytes(path, crate::svg_options::MAX_SVG_BYTES)
        .map_err(|e| format!("Read SVG failed: {e}"))?;
    let opt = crate::svg_options::usvg_options_for_data(&data);

    let tree = Tree::from_data(&data, &opt).map_err(|e| format!("SVG parse failed: {e}"))?;
    let size = tree.size();
    if size.width() == 0.0 || size.height() == 0.0 {
        return Err("SVG has zero size".into());
    }

    let max_side = size.width().max(size.height()) as f32;
    let scale = (max_dim as f32 / max_side).min(1.0);
    let target_w = (size.width() as f32 * scale).round() as u32;
    let target_h = (size.height() as f32 * scale).round() as u32;
    if target_w == 0 || target_h == 0 {
        return Err("SVG scaled size is zero".into());
    }

    let mut pixmap = Pixmap::new(target_w, target_h).ok_or("Failed to allocate pixmap")?;
    let transform = Transform::from_scale(scale, scale);
    let mut pixmap_mut = pixmap.as_mut();
    resvg::render(&tree, transform, &mut pixmap_mut);

    pixmap
        .save_png(cache_path)
        .map_err(|e| format!("Save SVG thumbnail failed: {e}"))?;

    Ok((target_w, target_h))
}

#[cfg(test)]
mod tests {
    use super::{Control, ThumbnailResult};
    use std::{
        fs,
        path::Path,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    fn render_svg_thumbnail(
        path: &Path,
        cache_path: &Path,
        max_dim: u32,
    ) -> ThumbnailResult<(u32, u32)> {
        let control = Control::new(Default::default(), Duration::from_secs(8));
        super::render_svg_thumbnail(path, cache_path, max_dim, &control)
    }

    fn render(svg: &str, max_dim: u32) -> image::RgbaImage {
        let dir = std::env::temp_dir().join(format!(
            "browsey-svg-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let input = dir.join("input.svg");
        let output = dir.join("thumbnail.png");
        fs::write(&input, svg).unwrap();
        let size = render_svg_thumbnail(&input, &output, max_dim).unwrap();
        let image = image::open(&output).unwrap().to_rgba8();
        assert_eq!(image.dimensions(), size);
        fs::remove_dir_all(dir).unwrap();
        image
    }

    #[test]
    fn arithmetic_filter_with_oversized_region_renders_without_panicking() {
        // resvg 0.48 fixes the clamped-layer arithmetic filter panic. Exercise
        // the real thumbnail path instead of keeping the old token blacklist.
        let image = render(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
          <defs><filter id="f" x="-100%" y="-100%" width="300%" height="300%">
            <feComposite in="SourceGraphic" in2="SourceGraphic" operator="arithmetic" k2="1"/>
          </filter></defs>
          <rect width="200" height="100" fill="red" filter="url(#f)"/>
        </svg>"#,
            64,
        );
        assert_eq!(image.dimensions(), (64, 32));
        assert!(image.get_pixel(32, 16)[0] > 200);
        assert!(image.get_pixel(32, 16)[3] > 200);
    }

    #[test]
    fn missing_height_uses_viewbox_aspect_ratio_and_nested_transform() {
        let image = render(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" viewBox="0 0 200 100">
          <svg x="0" y="0" width="100" height="100" transform="translate(100 0)">
            <rect width="100" height="100" fill="red"/>
          </svg>
        </svg>"#,
            100,
        );
        assert_eq!(image.dimensions(), (100, 50));
        assert_eq!(image.get_pixel(20, 25)[3], 0);
        assert!(image.get_pixel(75, 25)[0] > 200);
        assert!(image.get_pixel(75, 25)[3] > 200);
    }

    #[test]
    fn system_font_text_renders_with_the_maintained_font_stack() {
        let options = crate::svg_options::usvg_options_for_path(std::path::Path::new("text.svg"));
        let face = options
            .fontdb
            .faces()
            .next()
            .expect("system fonts required for SVG text");
        let family = face.families[0]
            .0
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        let image = render(
            &format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="60">
          <text x="5" y="45" font-size="36" font-family="{family}" fill="black">Browsey 123</text>
        </svg>"#
            ),
            300,
        );
        assert!(image.pixels().filter(|p| p[3] > 128).count() > 100);
    }

    #[test]
    fn external_image_href_is_not_loaded_from_filesystem() {
        let dir = std::env::temp_dir().join(format!(
            "browsey-svg-ext-href-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let secret_png = dir.join("secret.png");
        let red_img = image::RgbaImage::from_pixel(32, 32, image::Rgba([255, 0, 0, 255]));
        red_img.save(&secret_png).unwrap();

        let input = dir.join("input.svg");
        let output = dir.join("thumbnail.png");
        fs::write(
            &input,
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
                  <image href="{}" x="0" y="0" width="64" height="64"/>
                  <image href="/dev/zero" x="0" y="0" width="64" height="64"/>
                </svg>"#,
                secret_png.display()
            ),
        )
        .unwrap();

        let size = render_svg_thumbnail(&input, &output, 64).unwrap();
        let rendered = image::open(&output).unwrap().to_rgba8();
        assert_eq!(rendered.dimensions(), size);
        assert!(
            rendered.pixels().all(|p| p[3] == 0),
            "external image hrefs must never be resolved into the thumbnail"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn gzip_bomb_svg_is_rejected_without_unbounded_decompression() {
        use flate2::{write::GzEncoder, Compression};
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!(
            "browsey-svg-gzbomb-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let input = dir.join("bomb.svg");
        let output = dir.join("thumbnail.png");
        let mut encoder = GzEncoder::new(fs::File::create(&input).unwrap(), Compression::fast());
        let zeros = vec![b' '; 1024 * 1024];
        for _ in 0..18 {
            encoder.write_all(&zeros).unwrap();
        }
        encoder.finish().unwrap();

        let err = render_svg_thumbnail(&input, &output, 64)
            .expect_err("oversized compressed SVG must be rejected");
        assert!(
            err.to_string().contains("maximum allowed size"),
            "unexpected error: {err}"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn small_valid_gzipped_svg_renders_safely() {
        use flate2::{write::GzEncoder, Compression};
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!(
            "browsey-svg-valid-gz-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let input = dir.join("valid.svg");
        let output = dir.join("thumbnail.png");
        let mut encoder = GzEncoder::new(fs::File::create(&input).unwrap(), Compression::fast());
        encoder
            .write_all(
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="lime"/></svg>"#,
            )
            .unwrap();
        encoder.finish().unwrap();

        let size = render_svg_thumbnail(&input, &output, 64).unwrap();
        let rendered = image::open(&output).unwrap().to_rgba8();
        assert_eq!(rendered.dimensions(), size);
        assert!(rendered.get_pixel(32, 32)[1] > 200);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deeply_nested_svg_does_not_abort_the_process() {
        const CHILD: &str = "BROWSEY_TEST_NESTED_SVG";
        if let Some(input) = std::env::var_os(CHILD) {
            let input = std::path::PathBuf::from(input);
            assert!(render_svg_thumbnail(&input, &input.with_extension("png"), 64).is_err());
            return;
        }
        let dir = std::env::temp_dir().join(format!("browsey-svg-nested-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let input = dir.join("nested.svg");
        fs::write(
            &input,
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg">{}"#,
                "<g>".repeat(100_000)
            ),
        )
        .unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(format!(
                "{module}::deeply_nested_svg_does_not_abort_the_process"
            ))
            .env(CHILD, &input)
            .status()
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(status.success(), "renderer died: {status}");
    }

    #[test]
    fn excessive_filter_work_does_not_hold_a_worker_forever() {
        let dir = std::env::temp_dir().join(format!("browsey-svg-octaves-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let input = dir.join("octaves.svg");
        fs::write(&input, r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><filter id="f"><feTurbulence numOctaves="4000000000"/></filter><rect width="64" height="64" filter="url(#f)"/></svg>"#).unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = render_svg_thumbnail(&input, &input.with_extension("png"), 64);
            let _ = done.send(());
        });
        let outcome = finished.recv_timeout(std::time::Duration::from_secs(10));
        let _ = fs::remove_dir_all(&dir);
        assert!(outcome.is_ok(), "renderer still running after 10 s");
    }
}

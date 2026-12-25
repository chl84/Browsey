use crate::metadata::types::{ExtraMetadataField, ExtraMetadataSection};
use crate::metadata::{MetadataError, MetadataErrorCode, MetadataResult};
use bzip2::read::MultiBzDecoder;
use flate2::read::MultiGzDecoder;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use tar::{Archive, Entries};
use xz2::read::XzDecoder;
use zip::ZipArchive;
use zstd::stream::read::Decoder as ZstdDecoder;

const MAX_METADATA_ARCHIVE_ENTRIES: u64 = 50_000;
const MAX_METADATA_TAR_STREAM_BYTES: u64 = 64 * 1024 * 1024;

struct BoundedMetadataReader<R> {
    inner: R,
    read: u64,
    cap: u64,
}

impl<R: Read> BoundedMetadataReader<R> {
    fn new(inner: R, cap: u64) -> Self {
        Self {
            inner,
            read: 0,
            cap,
        }
    }
}

impl<R: Read> Read for BoundedMetadataReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let remaining = self.cap.saturating_sub(self.read);
        let limit = remaining.saturating_add(1).min(buf.len() as u64) as usize;
        let n = self.inner.read(&mut buf[..limit])?;
        self.read = self.read.saturating_add(n as u64);
        if self.read > self.cap {
            return Err(io::Error::other("Archive metadata scan size cap exceeded"));
        }
        Ok(n)
    }
}

impl<R: Seek> Seek for BoundedMetadataReader<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

pub fn collect(path: &Path) -> Vec<ExtraMetadataSection> {
    let Some(kind) = classify_archive(path) else {
        return Vec::new();
    };

    let mut fields: Vec<ExtraMetadataField> = Vec::new();
    fields.push(ExtraMetadataField::new(
        "archive_format",
        "Archive format",
        kind_label(kind),
    ));

    let metrics = match kind {
        ArchiveKind::Zip => zip_metrics(path).ok(),
        ArchiveKind::Tar
        | ArchiveKind::TarGz
        | ArchiveKind::TarBz2
        | ArchiveKind::TarXz
        | ArchiveKind::TarZstd => tar_metrics(path, kind).ok(),
        _ => None,
    };

    if let Some((entries, uncompressed)) = metrics {
        fields.push(ExtraMetadataField::new(
            "entries",
            "Entries",
            entries.to_string(),
        ));
        fields.push(ExtraMetadataField::new(
            "uncompressed_size",
            "Uncompressed size",
            format_bytes(uncompressed),
        ));
    }

    vec![ExtraMetadataSection::new("archive", "Archive").with_fields(fields)]
}

#[derive(Copy, Clone)]
enum ArchiveKind {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZstd,
    SevenZ,
    Rar,
    Gz,
    Bz2,
    Xz,
    Zstd,
}

fn classify_archive(path: &Path) -> Option<ArchiveKind> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        return Some(ArchiveKind::TarGz);
    }
    if name.ends_with(".tar.bz2") || name.ends_with(".tbz2") {
        return Some(ArchiveKind::TarBz2);
    }
    if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        return Some(ArchiveKind::TarXz);
    }
    if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
        return Some(ArchiveKind::TarZstd);
    }
    if name.ends_with(".tar") {
        return Some(ArchiveKind::Tar);
    }
    if name.ends_with(".zip") {
        return Some(ArchiveKind::Zip);
    }
    if name.ends_with(".7z") {
        return Some(ArchiveKind::SevenZ);
    }
    if name.ends_with(".rar") {
        return Some(ArchiveKind::Rar);
    }
    if name.ends_with(".gz") {
        return Some(ArchiveKind::Gz);
    }
    if name.ends_with(".bz2") {
        return Some(ArchiveKind::Bz2);
    }
    if name.ends_with(".xz") {
        return Some(ArchiveKind::Xz);
    }
    if name.ends_with(".zst") {
        return Some(ArchiveKind::Zstd);
    }
    None
}

fn kind_label(kind: ArchiveKind) -> &'static str {
    match kind {
        ArchiveKind::Zip => "ZIP",
        ArchiveKind::Tar => "TAR",
        ArchiveKind::TarGz => "TAR.GZ",
        ArchiveKind::TarBz2 => "TAR.BZ2",
        ArchiveKind::TarXz => "TAR.XZ",
        ArchiveKind::TarZstd => "TAR.ZST",
        ArchiveKind::SevenZ => "7Z",
        ArchiveKind::Rar => "RAR",
        ArchiveKind::Gz => "GZIP stream",
        ArchiveKind::Bz2 => "BZIP2 stream",
        ArchiveKind::Xz => "XZ stream",
        ArchiveKind::Zstd => "ZSTD stream",
    }
}

fn zip_metrics(path: &Path) -> MetadataResult<(u64, u64)> {
    let file = crate::fs_utils::open_regular_file_nofollow(path).map_err(|error| {
        MetadataError::from_external_message(format!("Failed to open zip: {error}"))
    })?;
    let mut archive = ZipArchive::new(file).map_err(|error| {
        MetadataError::from_external_message(format!("Failed to read zip: {error}"))
    })?;
    if archive.len() as u64 > MAX_METADATA_ARCHIVE_ENTRIES {
        return Err(MetadataError::from_external_message(
            "Archive exceeds metadata entry cap",
        ));
    }

    let mut entries = 0u64;
    let mut uncompressed = 0u64;
    for idx in 0..archive.len() {
        let file = archive.by_index_raw(idx).map_err(|error| {
            MetadataError::from_external_message(format!("Failed to read zip entry: {error}"))
        })?;
        if file.is_dir() {
            continue;
        }
        entries = entries.saturating_add(1);
        uncompressed = uncompressed.saturating_add(file.size());
    }
    Ok((entries, uncompressed))
}

fn tar_metrics(path: &Path, kind: ArchiveKind) -> MetadataResult<(u64, u64)> {
    let file = crate::fs_utils::open_regular_file_nofollow(path).map_err(|error| {
        MetadataError::from_external_message(format!("Failed to open archive: {error}"))
    })?;
    let reader = BufReader::new(file);
    match kind {
        ArchiveKind::Tar => {
            // Skips the contents, so the size cap only counts headers.
            let bounded = BoundedMetadataReader::new(reader, MAX_METADATA_TAR_STREAM_BYTES);
            count_tar_entries(Archive::new(bounded).entries_with_seek())
        }
        ArchiveKind::TarGz => tar_metrics_with_reader(MultiGzDecoder::new(reader)),
        ArchiveKind::TarBz2 => tar_metrics_with_reader(MultiBzDecoder::new(reader)),
        ArchiveKind::TarXz => tar_metrics_with_reader(XzDecoder::new_multi_decoder(reader)),
        ArchiveKind::TarZstd => {
            let decoder = ZstdDecoder::new(reader).map_err(|error| {
                MetadataError::from_external_message(format!("Failed to read zstd stream: {error}"))
            })?;
            tar_metrics_with_reader(decoder)
        }
        _ => Err(MetadataError::new(
            MetadataErrorCode::UnsupportedArchiveVariant,
            "Unsupported tar variant",
        )),
    }
}

fn tar_metrics_with_reader<R: Read>(reader: R) -> MetadataResult<(u64, u64)> {
    let bounded = BoundedMetadataReader::new(reader, MAX_METADATA_TAR_STREAM_BYTES);
    count_tar_entries(Archive::new(bounded).entries())
}

fn count_tar_entries<R: Read>(iter: io::Result<Entries<'_, R>>) -> MetadataResult<(u64, u64)> {
    let mut entries = 0u64;
    let mut seen_total = 0u64;
    let mut uncompressed = 0u64;

    let iter = iter.map_err(|error| {
        MetadataError::from_external_message(format!("Failed to iterate tar entries: {error}"))
    })?;
    for entry_result in iter {
        seen_total = seen_total.saturating_add(1);
        if seen_total > MAX_METADATA_ARCHIVE_ENTRIES {
            return Err(MetadataError::from_external_message(
                "Archive exceeds metadata entry cap",
            ));
        }
        let entry = entry_result.map_err(|error| {
            MetadataError::from_external_message(format!("Failed to read tar entry: {error}"))
        })?;
        let header = entry.header();
        if header.entry_type().is_dir() {
            continue;
        }
        entries = entries.saturating_add(1);
        let size = header.size().map_err(|error| {
            MetadataError::from_external_message(format!("Failed to read tar entry size: {error}"))
        })?;
        uncompressed = uncompressed.saturating_add(size);
    }
    Ok((entries, uncompressed))
}

fn format_bytes(bytes: u64) -> String {
    const KI: f64 = 1024.0;
    const MI: f64 = KI * 1024.0;
    const GI: f64 = MI * 1024.0;
    let value = bytes as f64;
    if value >= GI {
        format!("{:.2} GiB", value / GI)
    } else if value >= MI {
        format!("{:.2} MiB", value / MI)
    } else if value >= KI {
        format!("{:.2} KiB", value / KI)
    } else {
        format!("{bytes} B")
    }
}

//! Items taken from a trash folder. Their file name there is internal; the
//! `.trashinfo` record beside the payload holds the name they had before.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[cfg_attr(not(unix), allow(dead_code))]
pub(super) struct TrashedItem {
    pub(super) name: OsString,
    pub(super) info: PathBuf,
}

impl TrashedItem {
    /// `None` for anything that is not a payload with a readable record.
    #[cfg(unix)]
    pub(super) fn find(payload: &Path) -> Option<Self> {
        let files = payload.parent().filter(|dir| dir.ends_with("files"))?;
        let mut record = payload.file_name()?.to_os_string();
        record.push(".trashinfo");
        let info = files.with_file_name("info").join(record);
        let name = original_name(&read_record(&info)?)?;
        Some(Self { name, info })
    }

    #[cfg(not(unix))]
    pub(super) fn find(_payload: &Path) -> Option<Self> {
        None
    }
}

#[cfg(unix)]
fn read_record(info: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    const MAX_RECORD_BYTES: u64 = 64 * 1024;
    let mut record = Vec::new();
    crate::fs_utils::open_regular_file_nofollow(info)
        .ok()?
        .take(MAX_RECORD_BYTES)
        .read_to_end(&mut record)
        .ok()?;
    Some(record)
}

/// Reads records the way the Wastebasket view does: the first `Path` counts,
/// and its value is percent-encoded.
#[cfg(unix)]
fn original_name(record: &[u8]) -> Option<OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut lines = record.split(|byte| *byte == b'\n').map(<[u8]>::trim_ascii);
    if lines.next()? != b"[Trash Info]" {
        return None;
    }
    let path = lines.find_map(|line| {
        let split = line.iter().position(|byte| *byte == b'=')?;
        let (key, value) = (&line[..split], &line[split + 1..]);
        (key.trim_ascii() == b"Path").then(|| percent_decode(value.trim_ascii()))
    })?;
    let name = PathBuf::from(OsString::from_vec(path))
        .file_name()?
        .to_os_string();
    (!name.as_bytes().contains(&0)).then_some(name)
}

#[cfg(unix)]
fn percent_decode(value: &[u8]) -> Vec<u8> {
    let hex = |digit: u8| char::from(digit).to_digit(16);
    let mut out = Vec::with_capacity(value.len());
    let mut rest = value;
    while let Some((&byte, tail)) = rest.split_first() {
        let decoded = match (byte, tail) {
            (b'%', [high, low, ..]) => hex(*high).zip(hex(*low)),
            _ => None,
        };
        if let Some((high, low)) = decoded {
            out.push((high * 16 + low) as u8);
            rest = &tail[2..];
        } else {
            out.push(byte);
            rest = tail;
        }
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn the_original_name_is_read_like_the_wastebasket_view_reads_it() {
        let name = |record: &[u8]| original_name(record);
        assert_eq!(
            name(b"[Trash Info]\nPath=/home/u/holiday.jpg\nDeletionDate=2026-12-01T10:00:00\n"),
            Some("holiday.jpg".into())
        );
        assert_eq!(
            name(b" [Trash Info] \r\nX-Path=other\r\n Path = sub/Bl%C3%A5b%c3%a6r%2050%.txt \r\nPath=second\r\n"),
            Some("Blåbær 50%.txt".into())
        );
        assert_eq!(
            name(b"[Trash Info]\nPath=/home/u/%FFraw=name\n"),
            Some(OsString::from_vec(b"\xffraw=name".to_vec()))
        );
        for unusable in [
            &b""[..],
            b"[Trash Info]\nDeletionDate=2026-12-01T10:00:00\n",
            b"[Other]\nPath=/home/u/holiday.jpg\n",
            b"[Trash Info]\nPath=/\n",
            b"[Trash Info]\nPath=/home/..\n",
            b"[Trash Info]\nPath=/home/u/nul%00.txt\n",
        ] {
            assert_eq!(name(unusable), None, "{unusable:?}");
        }
    }
}

//! One small value for the state of a whole folder. It tells that something in
//! it changed, never what, so it suits records that are kept for a long time.
use std::{fs, io, path::Path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeFingerprint(blake3::Hash);

impl TreeFingerprint {
    /// Covers every name below `root` and the identity and version of what it
    /// names. Reads no file contents and follows no links.
    pub(crate) fn capture(root: &Path) -> io::Result<Self> {
        let mut hash = blake3::Hasher::new();
        visit(root, &mut hash)?;
        Ok(Self(hash.finalize()))
    }
}

fn visit(path: &Path, hash: &mut blake3::Hasher) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    describe(path, &meta, hash)?;
    if !meta.is_dir() {
        return Ok(());
    }
    let mut names = fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    // Two walks of an unchanged folder may list it in a different order.
    names.sort_unstable();
    hash.update(&(names.len() as u64).to_le_bytes());
    for name in names {
        let bytes = name.as_encoded_bytes();
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
        visit(&path.join(&name), hash)?;
    }
    Ok(())
}

/// A folder counts by identity only: its own times also move when it is renamed
/// or when something in it was added and removed again.
#[cfg(unix)]
fn describe(_path: &Path, meta: &fs::Metadata, hash: &mut blake3::Hasher) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let kind = u64::from(meta.mode() & libc::S_IFMT);
    for value in [kind, meta.dev(), meta.ino()] {
        hash.update(&value.to_le_bytes());
    }
    if !meta.is_dir() {
        hash.update(&meta.size().to_le_bytes());
        for value in [
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        ] {
            hash.update(&value.to_le_bytes());
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn describe(path: &Path, meta: &fs::Metadata, hash: &mut blake3::Hasher) -> io::Result<()> {
    let identity = super::FileIdentity::capture(path)
        .ok_or_else(|| io::Error::other("Cannot verify created item identity"))?;
    hash.update(format!("{identity:?}").as_bytes());
    if !meta.is_dir() {
        hash.update(&meta.len().to_le_bytes());
        hash.update(format!("{:?}", meta.modified()?).as_bytes());
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::performance_fixture::Fixture;
    use std::time::{Duration, Instant, SystemTime};

    #[test]
    fn every_kind_of_change_below_the_root_is_noticed() {
        let fixture = Fixture::new("tree-fingerprint");
        for change in [
            "none",
            "rename-root",
            "edit",
            "same-size-old-date",
            "add",
            "remove",
            "rename",
            "link",
        ] {
            let mut root = fixture.0.join(change);
            fs::create_dir_all(root.join("deep/empty")).unwrap();
            fs::write(root.join("deep/file.txt"), b"first").unwrap();
            fs::write(root.join("other.txt"), b"other").unwrap();
            let before = TreeFingerprint::capture(&root).unwrap();
            let file = root.join("deep/file.txt");
            match change {
                "none" => {}
                "rename-root" => {
                    let renamed = fixture.0.join("renamed");
                    fs::rename(&root, &renamed).unwrap();
                    root = renamed;
                }
                "edit" => fs::write(&file, b"second version").unwrap(),
                "same-size-old-date" => {
                    let modified = fs::metadata(&file).unwrap().modified().unwrap();
                    fs::write(&file, b"later").unwrap();
                    fs::File::options()
                        .write(true)
                        .open(&file)
                        .unwrap()
                        .set_times(fs::FileTimes::new().set_modified(modified))
                        .unwrap();
                }
                "add" => fs::create_dir(root.join("deep/empty/new")).unwrap(),
                "remove" => fs::remove_dir(root.join("deep/empty")).unwrap(),
                "rename" => fs::rename(&file, root.join("deep/file2.txt")).unwrap(),
                _ => std::os::unix::fs::symlink("nowhere", root.join("deep/link")).unwrap(),
            }
            let unchanged = TreeFingerprint::capture(&root).unwrap() == before;
            assert_eq!(
                unchanged,
                matches!(change, "none" | "rename-root"),
                "{change}"
            );
        }
    }

    #[test]
    #[ignore = "Timing of 100,000 disposable entries; run alone with --ignored --exact --nocapture"]
    fn hundred_thousand_entries_take_a_moment() {
        let fixture = Fixture::new("tree-fingerprint-large");
        let root = fixture.entries(100_000, true);
        let samples: Vec<f64> = (0..5)
            .map(|_| {
                let start = Instant::now();
                TreeFingerprint::capture(&root).unwrap();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        crate::performance_fixture::report(
            "creation-fingerprint-100000",
            &samples,
            serde_json::json!({ "bytesKept": std::mem::size_of::<TreeFingerprint>() }),
        );
        assert!(Duration::from_secs_f64(samples[0] / 1000.0) < Duration::from_secs(30));
        let _ = SystemTime::now();
    }
}

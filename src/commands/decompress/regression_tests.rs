use super::*;
use std::fs::File;
use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

struct Fixture(PathBuf);

#[test]
fn unrar_native_abi_and_stable_source_version_match_rust_bindings() {
    use std::mem::{offset_of, size_of};
    use unrar_sys::{HeaderData, HeaderDataEx, OpenArchiveData, OpenArchiveDataEx};
    let expected = [
        size_of::<HeaderData>(),
        size_of::<HeaderDataEx>(),
        size_of::<OpenArchiveData>(),
        size_of::<OpenArchiveDataEx>(),
        offset_of!(HeaderDataEx, comment_buffer),
        offset_of!(HeaderDataEx, redir_type),
        offset_of!(HeaderDataEx, archive_name_ex),
        offset_of!(OpenArchiveDataEx, callback),
        offset_of!(OpenArchiveDataEx, comment_buffer_w),
        offset_of!(OpenArchiveDataEx, mark_of_the_web),
        7,
        23,
        0,
    ];
    for (index, value) in expected.into_iter().enumerate() {
        assert_eq!(
            unsafe { unrar_sys::browsey_unrar_abi(index as u32) },
            value,
            "native ABI field {index}"
        );
    }
    assert_eq!(unsafe { unrar_sys::RARGetDllVersion() }, 10);
}
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "browsey-archive-regression-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn extract_password(path: &Path, password: Option<&str>) -> DecompressResult<ExtractResult> {
    do_extract_with_password(
        None,
        CancelState::default(),
        UndoState::default(),
        path.to_string_lossy().into_owned(),
        None,
        None,
        None,
        None,
        password,
    )
}

#[test]
fn tar_pax_size_overrides_nonzero_header_across_gnu_longname() {
    // PAX x -> GNU L -> file must apply the size to the file, never to L.
    // The base file header deliberately has a different, nonzero size.
    // These independently constructed bytes exercise both PAX security fixes.
    for longname in [false, true] {
        let root = Fixture::new();
        let path = root.0.join("pax.tar");
        let name = if longname {
            format!("root/{}.txt", "a".repeat(140))
        } else {
            "root/payload.txt".into()
        };
        let mut writer = tar::Builder::new(File::create(&path).unwrap());
        writer
            .append_pax_extensions([("size", &b"1024"[..])])
            .unwrap();
        if longname {
            let mut header = tar::Header::new_gnu();
            header.set_path("././@LongLink").unwrap();
            header.set_entry_type(tar::EntryType::GNULongName);
            header.set_mode(0o600);
            header.set_size(name.len() as u64 + 1);
            header.set_cksum();
            let mut data = name.as_bytes().to_vec();
            data.push(0);
            writer.append(&header, data.as_slice()).unwrap();
        }
        let mut header = tar::Header::new_gnu();
        header.set_path("root/payload.txt").unwrap();
        header.set_mode(0o600);
        header.set_size(512);
        header.set_cksum();
        let data = vec![b'A'; 1024];
        writer.append(&header, data.as_slice()).unwrap();
        let mut tail = tar::Header::new_gnu();
        tail.set_mode(0o600);
        tail.set_size(4);
        writer
            .append_data(&mut tail, "root/tail.txt", &b"tail"[..])
            .unwrap();
        writer.finish().unwrap();
        drop(writer);
        let result = extract_password(&path, None).unwrap();
        let destination = Path::new(&result.destination);
        assert_eq!(
            fs::read(destination.join(name.strip_prefix("root/").unwrap())).unwrap(),
            data
        );
        assert_eq!(fs::read(destination.join("tail.txt")).unwrap(), b"tail");
    }
}

fn expect_password_error(path: &Path, password: Option<&str>, code: &str) {
    let error = extract_password(path, password).err().expect("must fail");
    assert_eq!(error.code_str(), code, "{error}");
    assert_eq!(
        fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1,
        "failed extraction left outputs"
    );
}

#[test]
fn encrypted_zip_missing_wrong_correct_and_legacy_passwords() {
    use zip::{unstable::write::FileOptionsExt, write::SimpleFileOptions};
    for legacy in [false, true] {
        let root = Fixture::new();
        let path = root.0.join("protected.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        // A plaintext entry first verifies that rollback removes partial output on a later password failure.
        writer
            .start_file("plain.txt", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"public").unwrap();
        let opts = if legacy {
            SimpleFileOptions::default()
                .with_deprecated_encryption(b"pass")
                .unwrap()
        } else {
            SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "pass")
        };
        writer.start_file("secret.txt", opts).unwrap();
        writer.write_all(b"secret").unwrap();
        writer.finish().unwrap();
        expect_password_error(&path, None, "archive_password_required");
        // The password verifier (one ZipCrypto byte, two AES bytes) accepts a few
        // wrong passwords; those then fail as damaged encrypted data.
        expect_wrong_password_error(&path, "wrong");
        let result = extract_password(&path, Some("pass")).unwrap();
        assert_eq!(
            fs::read(Path::new(&result.destination).join("secret.txt")).unwrap(),
            b"secret"
        );
        assert_eq!(
            fs::read(Path::new(&result.destination).join("plain.txt")).unwrap(),
            b"public"
        );
    }
}

fn expect_wrong_password_error(path: &Path, password: &str) -> &'static str {
    let error = extract_password(path, Some(password))
        .err()
        .expect("wrong password must fail");
    let code = error.code_str();
    assert!(
        matches!(
            code,
            "archive_invalid_password" | "archive_password_or_corrupt"
        ),
        "{error}"
    );
    assert_eq!(
        fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1,
        "failed extraction left outputs"
    );
    code
}

#[test]
fn zipcrypto_wrong_password_past_the_check_byte_offers_a_password_retry() {
    // ZipCrypto verifies one byte, so about 1 in 256 wrong passwords reach the
    // deflate decoder with garbage. That must still offer a password retry, not
    // a generic extraction failure. 4096 candidates miss with p < 1e-6.
    use zip::{unstable::write::FileOptionsExt, write::SimpleFileOptions, CompressionMethod};
    let root = Fixture::new();
    let path = root.0.join("legacy.zip");
    let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
    writer
        .start_file(
            "secret.txt",
            SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .with_deprecated_encryption(b"pass")
                .unwrap(),
        )
        .unwrap();
    writer.write_all(&b"secret payload ".repeat(64)).unwrap();
    writer.finish().unwrap();
    let accepted = (0..4096).map(|i| format!("wrong-{i}")).find(|password| {
        expect_wrong_password_error(&path, password) == "archive_password_or_corrupt"
    });
    assert!(
        accepted.is_some(),
        "no wrong password passed the ZipCrypto check byte"
    );
}

#[test]
fn damaged_aes_zip_authentication_is_not_reported_as_success() {
    let root = Fixture::new();
    let path = root.0.join("damaged.zip");
    let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
    writer
        .start_file(
            "secret.txt",
            zip::write::SimpleFileOptions::default()
                .with_aes_encryption(zip::AesMode::Aes256, "pass"),
        )
        .unwrap();
    writer.write_all(b"secret").unwrap();
    writer.finish().unwrap();
    let mut archive = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
    let entry = archive.by_index_raw(0).unwrap();
    let auth_end = (entry.data_start().unwrap() + entry.compressed_size() - 1) as usize;
    drop(entry);
    drop(archive);
    let mut bytes = fs::read(&path).unwrap();
    bytes[auth_end] ^= 1;
    fs::write(&path, bytes).unwrap();
    expect_password_error(&path, Some("pass"), "archive_password_or_corrupt");
}

#[test]
fn sevenz_non_solid_archives_roundtrip_all_enabled_codecs() {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod};
    for method in [
        EncoderMethod::COPY,
        EncoderMethod::LZMA,
        EncoderMethod::LZMA2,
        EncoderMethod::BZIP2,
        EncoderMethod::DEFLATE,
        EncoderMethod::LZ4,
        EncoderMethod::ZSTD,
        EncoderMethod::BROTLI,
        EncoderMethod::PPMD,
    ] {
        let root = Fixture::new();
        let path = root.0.join("codecs.7z");
        let payload: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        let mut writer = ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        writer.set_content_methods(vec![EncoderConfiguration::new(method)]);
        for (name, data) in [
            ("first.bin", payload.as_slice()),
            ("second.txt", b"tail".as_slice()),
        ] {
            writer
                .push_archive_entry(ArchiveEntry::new_file(name), Some(data))
                .unwrap();
        }
        // Empty entries have no packed stream in the 7z format.
        writer
            .push_archive_entry::<&[u8]>(ArchiveEntry::new_file("empty.txt"), None)
            .unwrap();
        writer.finish().unwrap();
        let result =
            extract_password(&path, None).unwrap_or_else(|error| panic!("{method:?}: {error}"));
        let output = Path::new(&result.destination);
        assert_eq!(
            fs::read(output.join("first.bin")).unwrap(),
            payload,
            "{method:?}"
        );
        assert_eq!(
            fs::read(output.join("second.txt")).unwrap(),
            b"tail",
            "{method:?}"
        );
        assert_eq!(
            fs::metadata(output.join("empty.txt")).unwrap().len(),
            0,
            "{method:?}"
        );
    }
}

#[test]
fn encrypted_sevenz_supports_visible_and_encrypted_headers() {
    use sevenz_rust2::{
        encoder_options::{AesEncoderOptions, Lzma2Options},
        ArchiveEntry, ArchiveWriter, Password,
    };
    for encrypt_header in [false, true] {
        let root = Fixture::new();
        let path = root.0.join("protected.7z");
        let password = " blåbær🔑 ";
        let mut writer = ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        writer.set_encrypt_header(encrypt_header);
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::new(password)).into(),
            Lzma2Options::default().into(),
        ]);
        writer
            .push_archive_entry(
                ArchiveEntry::new_file("secret.txt"),
                Some(b"secret".as_slice()),
            )
            .unwrap();
        writer.finish().unwrap();
        expect_password_error(&path, None, "archive_password_required");
        expect_password_error(&path, Some("wrong"), "archive_password_or_corrupt");
        let result = extract_password(&path, Some(password)).unwrap();
        assert_eq!(
            fs::read(Path::new(&result.destination).join("secret.txt")).unwrap(),
            b"secret"
        );
    }
}

#[test]
fn encrypted_rar_supports_visible_and_encrypted_headers() {
    for (fixture, password) in [
        ("crypted.rar", "unrar"),
        ("comment-hpw-password.rar", "password"),
    ] {
        let root = Fixture::new();
        let path = root.0.join("protected.rar");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/rar")
                .join(fixture),
            &path,
        )
        .unwrap();
        expect_password_error(&path, None, "archive_password_required");
        let error = extract_password(&path, Some("wrong"))
            .err()
            .expect("wrong password must fail");
        assert!(
            matches!(
                error.code_str(),
                "archive_invalid_password" | "archive_password_or_corrupt"
            ),
            "{error}"
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        let result = extract_password(&path, Some(password)).unwrap();
        assert_eq!(
            fs::read(Path::new(&result.destination).join(".gitignore")).unwrap(),
            b"target\nCargo.lock\n"
        );
    }
}

#[test]
fn tar_gzip_preflight_honors_cancellation_and_declared_size_budget() {
    use std::sync::atomic::AtomicBool;
    let root = Fixture::new();
    let archive = root.0.join("scan.tar.gz");
    let encoder =
        flate2::write::GzEncoder::new(File::create(&archive).unwrap(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o600);
    header.set_size(4096);
    header.set_cksum();
    tar.append_data(&mut header, "root/file", io::repeat(0).take(4096))
        .unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    let cancelled = AtomicBool::new(true);
    let err = single_root_in_tar(
        &archive,
        ArchiveKind::TarGz,
        ScanControl {
            cancel: Some(&cancelled),
            max_bytes: 4096,
            ..ScanControl::default()
        },
    )
    .unwrap_err();
    assert!(is_cancelled_error(&err));
    let err = single_root_in_tar(
        &archive,
        ArchiveKind::TarGz,
        ScanControl {
            cancel: None,
            max_bytes: 32,
            ..ScanControl::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("size cap"));
}

#[test]
fn sevenz_empty_file_is_not_stripped_as_a_root_directory() {
    // Own fixture generated with bsdtar --format=7zip: one zero-byte empty.txt.
    const EMPTY_7Z: &[u8] = &[
        55, 122, 188, 175, 39, 28, 0, 3, 100, 235, 166, 77, 0, 0, 0, 0, 0, 0, 0, 0, 78, 0, 0, 0, 0,
        0, 0, 0, 250, 14, 29, 145, 1, 5, 1, 14, 1, 128, 15, 1, 128, 17, 21, 0, 101, 0, 109, 0, 112,
        0, 116, 0, 121, 0, 46, 0, 116, 0, 120, 0, 116, 0, 0, 0, 20, 10, 1, 0, 173, 58, 138, 103,
        240, 77, 221, 1, 18, 10, 1, 0, 173, 58, 138, 103, 240, 77, 221, 1, 19, 10, 1, 0, 173, 58,
        138, 103, 240, 77, 221, 1, 21, 6, 1, 0, 32, 128, 164, 129, 0, 0,
    ];
    let root = Fixture::new();
    let archive = root.0.join("empty.7z");
    fs::write(&archive, EMPTY_7Z).unwrap();
    assert_eq!(
        single_root_in_7z(&archive, ScanControl::default()).unwrap(),
        None
    );
    let result = do_extract_impl(
        None,
        CancelState::default(),
        UndoState::default(),
        archive.to_string_lossy().into_owned(),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let file = PathBuf::from(result.destination).join("empty.txt");
    assert!(file.is_file());
    assert_eq!(fs::metadata(file).unwrap().len(), 0);
}

#[cfg(unix)]
#[test]
fn zip_restores_private_executable_and_directory_modes_without_special_bits() {
    use std::os::unix::fs::PermissionsExt;
    let root = Fixture::new();
    let archive = root.0.join("modes.zip");
    let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
    zip.add_directory(
        "root/",
        zip::write::SimpleFileOptions::default().unix_permissions(0o700),
    )
    .unwrap();
    for (name, mode) in [("private", 0o600), ("run", 0o755), ("unsafe", 0o6755)] {
        zip.start_file(
            format!("root/{name}"),
            zip::write::SimpleFileOptions::default().unix_permissions(mode),
        )
        .unwrap();
        zip.write_all(b"payload").unwrap();
    }
    zip.finish().unwrap();
    let result = do_extract_impl(
        None,
        CancelState::default(),
        UndoState::default(),
        archive.to_string_lossy().into_owned(),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let dest = PathBuf::from(result.destination);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&dest), 0o700);
    assert_eq!(mode(&dest.join("private")), 0o600);
    assert_eq!(mode(&dest.join("run")), 0o755);
    assert_eq!(mode(&dest.join("unsafe")), 0o755);
}

#[cfg(unix)]
#[test]
fn tar_restores_modes_and_defers_read_only_directory_until_children_are_written() {
    use std::os::unix::fs::PermissionsExt;
    let root = Fixture::new();
    let archive = root.0.join("modes.tar");
    let mut tar = tar::Builder::new(File::create(&archive).unwrap());
    let mut dir = tar::Header::new_gnu();
    dir.set_entry_type(tar::EntryType::Directory);
    dir.set_mode(0o500);
    dir.set_size(0);
    dir.set_cksum();
    tar.append_data(&mut dir, "root/", io::empty()).unwrap();
    let mut file = tar::Header::new_gnu();
    file.set_mode(0o600);
    file.set_size(3);
    file.set_cksum();
    tar.append_data(&mut file, "root/private", &b"abc"[..])
        .unwrap();
    let mut executable = tar::Header::new_gnu();
    executable.set_mode(0o6755);
    executable.set_size(3);
    executable.set_cksum();
    tar.append_data(&mut executable, "root/run", &b"run"[..])
        .unwrap();
    tar.finish().unwrap();
    drop(tar);
    let result = do_extract_impl(
        None,
        CancelState::default(),
        UndoState::default(),
        archive.to_string_lossy().into_owned(),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let dest = PathBuf::from(result.destination);
    assert_eq!(fs::read(dest.join("private")).unwrap(), b"abc");
    assert_eq!(
        fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
        0o500
    );
    assert_eq!(
        fs::metadata(dest.join("private"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(dest.join("run")).unwrap().permissions().mode() & 0o7777,
        0o755
    );
    fs::set_permissions(dest, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn conflict_rename_preserves_tar_gzip_detection_and_extraction() {
    let root = Fixture::new();
    let original = root.0.join("archive.tar.gz");
    let file = fs::File::create(&original).unwrap();
    let gzip = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut archive = tar::Builder::new(gzip);
    let mut header = tar::Header::new_gnu();
    header.set_size(9);
    header.set_mode(0o600);
    header.set_cksum();
    archive
        .append_data(&mut header, "demo.txt", &b"generated"[..])
        .unwrap();
    archive.into_inner().unwrap().finish().unwrap();
    let renamed = crate::fs_utils::unique_path(&original);
    assert_eq!(renamed.file_name().unwrap(), "archive-1.tar.gz");
    fs::copy(&original, &renamed).unwrap();
    assert!(matches!(
        detect_archive(&renamed).unwrap(),
        ArchiveKind::TarGz
    ));
    let result = extract_password(&renamed, None).unwrap();
    assert_eq!(
        fs::read(Path::new(&result.destination).join("demo.txt")).unwrap(),
        b"generated"
    );
    assert!(original.exists());
}

#[test]
fn multi_stream_bzip2_is_decompressed_completely() {
    let root = Fixture::new();
    let path = root.0.join("dump.txt.bz2");
    let mut bytes = Vec::new();
    for part in [b"first ", b"second"] {
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        encoder.write_all(part).unwrap();
        bytes.extend(encoder.finish().unwrap());
    }
    fs::write(&path, bytes).unwrap();
    let result = extract_password(&path, None).unwrap();
    assert_eq!(fs::read(&result.destination).unwrap(), b"first second");
}

#[test]
fn damaged_tar_gzip_is_not_reported_as_success() {
    let root = Fixture::new();
    let path = root.0.join("damaged.tar.gz");
    let encoder =
        flate2::write::GzEncoder::new(File::create(&path).unwrap(), flate2::Compression::none());
    let mut archive = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o600);
    header.set_size(4096);
    archive
        .append_data(&mut header, "root/photo.jpg", io::repeat(b'P').take(4096))
        .unwrap();
    archive.into_inner().unwrap().finish().unwrap();
    let mut bytes = fs::read(&path).unwrap();
    let payload = bytes.windows(64).position(|w| w == [b'P'; 64]).unwrap();
    bytes[payload + 100] ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(extract_password(&path, None).is_err());
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
}

#[test]
fn repeated_tar_member_extracts_the_newest_version() {
    let root = Fixture::new();
    let path = root.0.join("backup.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    for content in [&b"version 1"[..], &b"version 2, current"[..]] {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o600);
        header.set_size(content.len() as u64);
        archive
            .append_data(&mut header, "backup/notes.txt", content)
            .unwrap();
    }
    archive.finish().unwrap();
    drop(archive);
    let result = extract_password(&path, None).unwrap();
    assert_eq!(
        fs::read(Path::new(&result.destination).join("notes.txt")).unwrap(),
        b"version 2, current"
    );
}

#[test]
fn tar_hard_links_keep_their_content() {
    let root = Fixture::new();
    let path = root.0.join("links.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    let mut file = tar::Header::new_gnu();
    file.set_mode(0o600);
    file.set_size(7);
    archive
        .append_data(&mut file, "root/a.txt", &b"content"[..])
        .unwrap();
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Link);
    link.set_mode(0o600);
    link.set_size(0);
    archive
        .append_link(&mut link, "root/b.txt", "root/a.txt")
        .unwrap();
    archive.finish().unwrap();
    drop(archive);
    let result = extract_password(&path, None).unwrap();
    assert_eq!(
        fs::read(Path::new(&result.destination).join("b.txt")).unwrap(),
        b"content"
    );
}

#[cfg(unix)]
#[test]
fn zip_names_starting_with_a_letter_and_colon_are_kept() {
    let root = Fixture::new();
    let path = root.0.join("course.zip");
    let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
    for name in ["course/A: Intro.txt", "course/B: Intro.txt"] {
        writer
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(name.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
    let result = extract_password(&path, None).unwrap();
    assert_eq!(result.skipped_entries, 0);
    assert!(Path::new(&result.destination)
        .join("A: Intro.txt")
        .is_file());
}

#[test]
fn git_archive_tarball_has_one_root_and_no_skipped_entries() {
    let root = Fixture::new();
    let path = root.0.join("project-1.0.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    let comment = b"52 comment=0123456789abcdef0123456789abcdef01234567\n";
    let mut global = tar::Header::new_ustar();
    global.set_entry_type(tar::EntryType::XGlobalHeader);
    global.set_mode(0o666);
    global.set_size(comment.len() as u64);
    archive
        .append_data(&mut global, "pax_global_header", &comment[..])
        .unwrap();
    let mut file = tar::Header::new_ustar();
    file.set_mode(0o644);
    file.set_size(4);
    archive
        .append_data(&mut file, "project-1.0/README.md", &b"read"[..])
        .unwrap();
    archive.finish().unwrap();
    drop(archive);
    let result = extract_password(&path, None).unwrap();
    assert_eq!(result.skipped_entries, 0);
    assert!(Path::new(&result.destination).join("README.md").is_file());
}

#[test]
fn extraction_restores_modification_times() {
    let root = Fixture::new();
    let path = root.0.join("dated.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o600);
    header.set_size(1);
    header.set_mtime(1_000_000_000);
    archive
        .append_data(&mut header, "root/old.txt", &b"x"[..])
        .unwrap();
    archive.finish().unwrap();
    drop(archive);
    let result = extract_password(&path, None).unwrap();
    let modified = fs::metadata(Path::new(&result.destination).join("old.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(
        modified,
        UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)
    );
}

#[test]
fn undo_takes_back_an_extraction_only_while_it_is_unchanged() {
    for change in ["none", "rename-undone", "edit"] {
        let root = Fixture::new();
        let path = root.0.join("project.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default().unix_permissions(0o555);
        writer.add_directory("project/docs/", options).unwrap();
        writer
            .start_file("project/docs/plan.txt", options.unix_permissions(0o644))
            .unwrap();
        writer.write_all(b"plan").unwrap();
        writer.finish().unwrap();
        let undo = UndoState::default();
        let result = do_extract_impl(
            None,
            CancelState::default(),
            undo.clone(),
            path.to_string_lossy().into_owned(),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let destination = PathBuf::from(result.destination);
        let plan = destination.join("docs/plan.txt");
        match change {
            "none" => {}
            "rename-undone" => {
                let (from, to) = (destination.clone(), root.0.join("renamed"));
                undo.record(Action::Rename { from, to }).unwrap();
                undo.undo().unwrap();
            }
            _ => fs::write(&plan, b"plan with hours of work").unwrap(),
        }
        let undone = undo.undo();
        assert_eq!(undone.is_ok(), change != "edit", "{change}: {undone:?}");
        assert_eq!(destination.exists(), change == "edit");
        if change == "edit" {
            assert_eq!(fs::read(&plan).unwrap(), b"plan with hours of work");
        } else {
            undo.redo().unwrap();
            assert_eq!(fs::read(&plan).unwrap(), b"plan");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let writable = fs::Permissions::from_mode(0o755);
            fs::set_permissions(destination.join("docs"), writable).unwrap();
        }
    }
}

use super::util::streams::tests::{encode, CODECS};

fn tar_header(mode: u32, size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_mode(mode);
    header.set_size(size);
    header
}

fn tar_with_files(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    for (name, content) in files {
        let mut header = tar_header(0o600, content.len() as u64);
        archive.append_data(&mut header, name, *content).unwrap();
    }
    archive.into_inner().unwrap()
}

fn tar_suffix(codec: Codec) -> &'static str {
    match codec {
        Codec::Gzip => "tar.gz",
        Codec::Bzip2 => "tar.bz2",
        Codec::Xz => "tar.xz",
        Codec::Zstd => "tar.zst",
    }
}

fn modified(path: &Path) -> std::time::SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + std::time::Duration::from_secs(seconds)
}

#[test]
fn incomplete_or_damaged_compressed_tars_leave_nothing_behind() {
    // Everything the tar format needs is intact. Only the end of the stream is wrong.
    let tar = tar_with_files(&[("root/photo.jpg", &[b'P'; 4096])]);
    for codec in CODECS {
        let good = encode(codec, &tar);
        let mut damaged = good.clone();
        let checksum = good.len() - 3;
        damaged[checksum] ^= 0x10;
        for bytes in [&damaged[..], &good[..good.len() - 1]] {
            let root = Fixture::new();
            let path = root.0.join(format!("damaged.{}", tar_suffix(codec)));
            fs::write(&path, bytes).unwrap();
            let error = extract_password(&path, None).err().expect("must fail");
            assert_eq!(error.code_str(), "extract_failed", "{codec:?}: {error}");
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1, "{codec:?}");
        }
    }
}

#[test]
fn data_after_a_complete_compressed_tar_does_not_matter() {
    let tar = tar_with_files(&[("root/a.txt", b"content")]);
    for codec in CODECS {
        let (first, second) = tar.split_at(700);
        let streams = [encode(codec, first), encode(codec, second)].concat();
        for tail in [&[][..], &[0; 10_240], b"appended signature"] {
            let root = Fixture::new();
            let path = root.0.join(format!("whole.{}", tar_suffix(codec)));
            fs::write(&path, [&streams, tail].concat()).unwrap();
            let result = extract_password(&path, None)
                .unwrap_or_else(|error| panic!("{codec:?} {}: {error}", tail.len()));
            let file = Path::new(&result.destination).join("a.txt");
            assert_eq!(fs::read(file).unwrap(), b"content");
        }
        // The same bytes in the middle of the archive are a missing part.
        let root = Fixture::new();
        let path = root.0.join(format!("torn.{}", tar_suffix(codec)));
        fs::write(&path, [&encode(codec, first)[..], b"damaged"].concat()).unwrap();
        assert!(extract_password(&path, None).is_err(), "{codec:?}");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }
}

#[test]
fn hard_links_are_copied_or_counted_but_never_reported_as_symlinks() {
    let root = Fixture::new();
    fs::write(root.0.join("outside.txt"), b"outside").unwrap();
    let path = root.0.join("links.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    let file = |archive: &mut tar::Builder<File>, name: &str, content: &[u8]| {
        let mut header = tar_header(0o640, content.len() as u64);
        header.set_mtime(1_000_000_000);
        archive.append_data(&mut header, name, content).unwrap();
    };
    let link = |archive: &mut tar::Builder<File>, kind, name: &str, target: &str| {
        let mut header = tar_header(0o640, 0);
        header.set_entry_type(kind);
        header.set_mtime(1_000_000_000);
        archive.append_link(&mut header, name, target).unwrap();
    };
    use tar::EntryType::{Link, Symlink};
    file(&mut archive, "root/a.txt", b"first");
    link(&mut archive, Link, "root/b.txt", "root/a.txt");
    link(&mut archive, Link, "root/sub/c.txt", "./root/b.txt");
    // GNU tar writes this when the same file is named twice.
    link(&mut archive, Link, "root/a.txt", "root/a.txt");
    file(&mut archive, "root/a.txt", b"second");
    link(&mut archive, Symlink, "root/link", "a.txt");
    link(&mut archive, Link, "root/link2", "root/link");
    link(&mut archive, Link, "root/missing", "root/nowhere");
    link(&mut archive, Link, "root/escape", "../outside.txt");
    archive.finish().unwrap();
    drop(archive);

    let result = extract_password(&path, None).unwrap();
    let output = Path::new(&result.destination);
    assert_eq!(fs::read(output.join("a.txt")).unwrap(), b"second");
    for name in ["b.txt", "sub/c.txt"] {
        assert_eq!(fs::read(output.join(name)).unwrap(), b"first", "{name}");
        assert_eq!(modified(&output.join(name)), at(1_000_000_000), "{name}");
    }
    assert_eq!(result.skipped_symlinks, 1);
    assert_eq!(result.skipped_entries, 3);
    // Copies, so editing one name leaves the others alone.
    fs::write(output.join("b.txt"), b"edited").unwrap();
    assert_eq!(fs::read(output.join("sub/c.txt")).unwrap(), b"first");
}

const SPARSE_SIZE: u64 = 3 << 20;

fn sparse_tar(pax: bool, map: &str) -> Vec<u8> {
    let data = [[b'D'; 512], [b'T'; 512]].concat();
    let mut archive = tar::Builder::new(Vec::new());
    if pax {
        let size = SPARSE_SIZE.to_string();
        archive
            .append_pax_extensions([
                ("GNU.sparse.major", &b"1"[..]),
                ("GNU.sparse.minor", b"0"),
                ("GNU.sparse.name", b"disk.img"),
                ("GNU.sparse.realsize", size.as_bytes()),
                ("mtime", b"1000000000.5"),
            ])
            .unwrap();
        let mut stored = map.as_bytes().to_vec();
        stored.resize(stored.len().next_multiple_of(512), 0);
        stored.extend(data);
        let mut header = tar_header(0o600, stored.len() as u64);
        archive
            .append_data(&mut header, "GNUSparseFile.0/disk.img", stored.as_slice())
            .unwrap();
    } else {
        let mut header = tar_header(0o600, data.len() as u64);
        header.set_entry_type(tar::EntryType::GNUSparse);
        header.set_path("disk.img").unwrap();
        let gnu = header.as_gnu_mut().unwrap();
        gnu.set_real_size(SPARSE_SIZE);
        for (area, offset, length) in [(0, 1 << 20, 512), (1, 2 << 20, 512), (2, SPARSE_SIZE, 0)] {
            gnu.sparse[area].set_offset(offset);
            gnu.sparse[area].set_length(length);
        }
        header.set_cksum();
        archive.append(&header, data.as_slice()).unwrap();
    }
    let mut header = tar_header(0o600, 4);
    archive
        .append_data(&mut header, "tail.txt", &b"tail"[..])
        .unwrap();
    archive.into_inner().unwrap()
}

#[test]
fn sparse_files_are_extracted_with_their_holes() {
    // GNU tar writes the first form, and bsdtar and `tar --format=posix` the second.
    for pax in [false, true] {
        let root = Fixture::new();
        let path = root.0.join("image.tar");
        let map = format!("3\n{}\n512\n{}\n512\n{SPARSE_SIZE}\n0\n", 1 << 20, 2 << 20);
        fs::write(&path, sparse_tar(pax, &map)).unwrap();
        let result = extract_password(&path, None).unwrap();
        assert_eq!(result.skipped_entries, 0);
        let output = Path::new(&result.destination);
        assert_eq!(output, root.0.join("image"), "pax {pax}");
        assert_eq!(fs::read(output.join("tail.txt")).unwrap(), b"tail");
        let image = output.join("disk.img");
        let mut expected = vec![0; SPARSE_SIZE as usize];
        expected[1 << 20..(1 << 20) + 512].fill(b'D');
        expected[2 << 20..(2 << 20) + 512].fill(b'T');
        assert!(fs::read(&image).unwrap() == expected, "pax {pax}");
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let used = fs::metadata(&image).unwrap().blocks() * 512;
            assert!(used < SPARSE_SIZE / 2, "pax {pax}: {used} bytes on disk");
        }
        if pax {
            let half_a_second = std::time::Duration::from_millis(500);
            assert_eq!(modified(&image), at(1_000_000_000) + half_a_second);
        }
    }
}

#[test]
fn invalid_sparse_maps_are_refused() {
    let size = SPARSE_SIZE;
    for map in [
        "",
        "x\n",
        "1\n0\n",
        "99999999999\n",
        "99999999999999999999999\n",
        "2\n512\n512\n0\n512\n",
        &format!("1\n{size}\n512\n"),
        &format!("1\n0\n{size}\n"),
        &format!("1\n512\n{}\n", u64::MAX),
    ] {
        let root = Fixture::new();
        let path = root.0.join("crafted.tar");
        fs::write(&path, sparse_tar(true, map)).unwrap();
        assert!(extract_password(&path, None).is_err(), "{map:?}");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1, "{map:?}");
    }
}

#[test]
fn unknown_sparse_formats_are_counted_instead_of_corrupted() {
    let root = Fixture::new();
    let path = root.0.join("old.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    archive
        .append_pax_extensions([
            ("GNU.sparse.size", &b"4096"[..]),
            ("GNU.sparse.numblocks", b"1"),
            ("GNU.sparse.map", b"3584,512"),
        ])
        .unwrap();
    let mut header = tar_header(0o600, 512);
    archive
        .append_data(&mut header, "root/disk.img", &[b'D'; 512][..])
        .unwrap();
    let mut header = tar_header(0o600, 1);
    archive
        .append_data(&mut header, "root/other.txt", &b"x"[..])
        .unwrap();
    archive.finish().unwrap();
    drop(archive);
    let result = extract_password(&path, None).unwrap();
    assert_eq!(result.skipped_entries, 1);
    assert!(!Path::new(&result.destination).join("disk.img").exists());
}

#[test]
fn old_tar_directories_are_recognized_by_their_trailing_slash() {
    let root = Fixture::new();
    let path = root.0.join("v7.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    for (name, content) in [
        ("root/", ""),
        ("root/dir/", ""),
        ("root/dir/file", "content"),
    ] {
        let mut header = tar::Header::new_old();
        header.set_path(name).unwrap();
        header.set_mode(0o700);
        header.set_size(content.len() as u64);
        header.set_cksum();
        archive.append(&header, content.as_bytes()).unwrap();
    }
    archive.finish().unwrap();
    drop(archive);
    let result = extract_password(&path, None).unwrap();
    assert_eq!(result.skipped_entries, 0);
    let output = Path::new(&result.destination);
    assert_eq!(output, root.0.join("root"));
    assert_eq!(fs::read(output.join("dir/file")).unwrap(), b"content");
}

#[test]
fn directories_keep_their_dates_after_their_contents_are_written() {
    let root = Fixture::new();
    let path = root.0.join("dated.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    let mut add = |name: &str, kind, mtime, content: &[u8]| {
        let mut header = tar_header(0o500, content.len() as u64);
        header.set_entry_type(kind);
        header.set_mtime(mtime);
        archive.append_data(&mut header, name, content).unwrap();
    };
    use tar::EntryType::{Directory, Regular};
    add("root/", Directory, 1_000_000_000, b"");
    add("root/sub/", Directory, 1_100_000_000, b"");
    add("root/sub/a.txt", Regular, 1_200_000_000, b"a");
    add("root/b.txt", Regular, 1_300_000_000, b"b");
    archive.finish().unwrap();
    drop(archive);
    let result = extract_password(&path, None).unwrap();
    let output = PathBuf::from(&result.destination);
    for (name, expected) in [
        ("", 1_000_000_000),
        ("sub", 1_100_000_000),
        ("sub/a.txt", 1_200_000_000),
        ("b.txt", 1_300_000_000),
    ] {
        assert_eq!(modified(&output.join(name)), at(expected), "{name:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in [output.clone(), output.join("sub")] {
            let mode = fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o500);
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
}

#[test]
fn dates_beyond_the_calendar_are_not_restored() {
    let root = Fixture::new();
    let path = root.0.join("absurd.tar");
    let mut archive = tar::Builder::new(File::create(&path).unwrap());
    archive
        .append_pax_extensions([("mtime", &b"1700000000000000"[..])])
        .unwrap();
    let mut header = tar_header(0o600, 1);
    header.set_mtime(1_700_000_000_000_000);
    archive
        .append_data(&mut header, "root/a.txt", &b"x"[..])
        .unwrap();
    archive.finish().unwrap();
    drop(archive);
    let before = SystemTime::now() - std::time::Duration::from_secs(60);
    let result = extract_password(&path, None).unwrap();
    let modified = modified(&Path::new(&result.destination).join("a.txt"));
    assert!(modified >= before && modified <= SystemTime::now());
}

fn zip_with(entries: &[(&str, zip::write::SimpleFileOptions)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for (name, options) in entries {
        writer.start_file(*name, *options).unwrap();
        writer.write_all(name.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[cfg(unix)]
#[test]
fn zip_names_follow_the_rules_of_the_system_that_wrote_them() {
    use zip::{write::SimpleFileOptions, System};
    let unix = SimpleFileOptions::default().system(System::Unix);
    let dos = SimpleFileOptions::default().system(System::Dos);
    for (name, options, expected) in [
        ("top/a\\b.txt", unix, Some("top/a\\b.txt")),
        ("top/trailing\\", unix, Some("top/trailing\\")),
        ("top\\dir\\c.txt", dos, Some("top/dir/c.txt")),
        ("/top/d.txt", unix, Some("top/d.txt")),
        ("top/./x/../e.txt", unix, Some("top/e.txt")),
        ("top/con:1.txt", unix, Some("top/con:1.txt")),
        ("top/../../f.txt", unix, None),
        ("..\\g.txt", dos, None),
    ] {
        let root = Fixture::new();
        let path = root.0.join("names.zip");
        // The second file keeps the archive from having a single root folder.
        fs::write(&path, zip_with(&[(name, options), ("other", unix)])).unwrap();
        let result = extract_password(&path, None).unwrap();
        let output = Path::new(&result.destination);
        assert_eq!(result.skipped_entries, usize::from(expected.is_none()));
        if let Some(expected) = expected {
            assert_eq!(
                fs::read(output.join(expected)).unwrap(),
                name.as_bytes(),
                "{name}"
            );
        }
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 2, "{name}");
    }
}

#[test]
fn zip_dates_prefer_the_exact_field_over_local_dos_time() {
    use chrono::TimeZone;
    let local = |hour, minute, second| {
        chrono::Local
            .with_ymd_and_hms(2015, 7, 1, hour, minute, second)
            .unwrap()
    };
    let options = zip::write::SimpleFileOptions::default()
        .last_modified_time(zip::DateTime::from_date_and_time(2015, 7, 1, 13, 37, 42).unwrap());
    let plain = zip_with(&[("root/a.txt", options)]);

    // Insert an extended timestamp in both headers, as Info-ZIP does.
    let field = |seconds: u32| {
        let mut field = vec![0x55, 0x54, 5, 0, 1];
        field.extend(seconds.to_le_bytes());
        field
    };
    let exact = {
        let field = field(1_234_567_891);
        let central = plain.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        let end = plain.windows(4).position(|w| w == b"PK\x05\x06").unwrap();
        let mut bytes = plain.clone();
        let length = field.len() as u8;
        bytes[end + 12] += length;
        bytes[end + 16] += length;
        bytes[central + 30] += length;
        bytes[28] += length;
        bytes.splice(end..end, field.iter().copied());
        let name = "root/a.txt".len();
        bytes.splice(30 + name..30 + name, field.iter().copied());
        bytes
    };
    for (bytes, expected) in [
        (plain, SystemTime::from(local(13, 37, 42))),
        (exact, at(1_234_567_891)),
    ] {
        let root = Fixture::new();
        let path = root.0.join("dated.zip");
        fs::write(&path, bytes).unwrap();
        let result = extract_password(&path, None).unwrap();
        let file = Path::new(&result.destination).join("a.txt");
        assert_eq!(modified(&file), expected);
    }
}

#[test]
fn sevenz_restores_dates_and_the_last_of_repeated_entries() {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, NtTime};
    let root = Fixture::new();
    let path = root.0.join("dated.7z");
    let mut writer = ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
    let dated = |mut entry: ArchiveEntry, seconds| {
        entry.has_last_modified_date = true;
        entry.last_modified_date = NtTime::try_from(at(seconds)).unwrap();
        entry
    };
    for content in [&b"old"[..], b"newer"] {
        let entry = dated(ArchiveEntry::new_file("root/a.txt"), 1_000_000_000);
        writer.push_archive_entry(entry, Some(content)).unwrap();
    }
    let folder = dated(ArchiveEntry::new_directory("root"), 1_100_000_000);
    writer.push_archive_entry::<&[u8]>(folder, None).unwrap();
    writer.finish().unwrap();
    let result = extract_password(&path, None).unwrap();
    let output = Path::new(&result.destination);
    assert_eq!(fs::read(output.join("a.txt")).unwrap(), b"newer");
    assert_eq!(modified(&output.join("a.txt")), at(1_000_000_000));
    assert_eq!(modified(output), at(1_100_000_000));
    assert_eq!(result.skipped_entries, 0);
}

#[test]
fn single_files_get_the_stored_date_or_that_of_the_compressed_file() {
    let set_modified = |path: &Path, time| {
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    };
    for (stored, expected) in [(1_234_567_890, 1_234_567_890), (0, 1_000_000_000)] {
        let root = Fixture::new();
        let path = root.0.join("notes.txt.gz");
        let mut encoder = flate2::GzBuilder::new()
            .mtime(stored)
            .write(File::create(&path).unwrap(), flate2::Compression::fast());
        encoder.write_all(b"content").unwrap();
        encoder.finish().unwrap();
        set_modified(&path, at(1_000_000_000));
        let result = extract_password(&path, None).unwrap();
        assert_eq!(modified(Path::new(&result.destination)), at(expected));
    }
}

#[test]
fn finished_files_survive_without_an_undo_slot() {
    const CHILD: &str = "BROWSEY_TEST_NO_UNDO_SLOT";
    if std::env::var_os(CHILD).is_some() {
        let root = Fixture::new();
        let path = root.0.join("a.tar");
        fs::write(&path, tar_with_files(&[("root/a.txt", b"content")])).unwrap();
        assert!(temp_backup_path(&path).is_err(), "undo storage must fail");
        let result = extract_password(&path, None).unwrap();
        let file = Path::new(&result.destination).join("a.txt");
        assert_eq!(fs::read(file).unwrap(), b"content");
        return;
    }
    let module = module_path!().split_once("::").unwrap().1;
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!(
            "{module}::finished_files_survive_without_an_undo_slot"
        ))
        .env(CHILD, "1")
        .env("BROWSEY_UNDO_DIR", "/dev/null/undo")
        .status()
        .unwrap();
    assert!(status.success());
}

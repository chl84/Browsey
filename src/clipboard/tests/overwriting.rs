//! Items with the same name in one paste, and the numbers given to taken names.
use super::*;

#[test]
fn overwrite_keeps_same_named_items_of_two_merged_folders() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    for mode in ["cut", "copy"] {
        let root = uniq_path("merge-two-sources");
        let sources = [root.join("2024/photos"), root.join("2025/photos")];
        let dest = root.join("dest");
        write_file(&sources[0].join("img.jpg"), b"2024");
        write_file(&sources[0].join("new/a.jpg"), b"2024 new");
        write_file(&sources[0].join("old/b.jpg"), b"2024 old");
        write_file(&sources[1].join("img.jpg"), b"2025");
        write_file(&sources[1].join("new/a.jpg"), b"2025 new");
        // A file must not replace a folder that just received items either.
        write_file(&sources[1].join("old"), b"2025 old");
        write_file(&dest.join("photos/img.jpg"), b"before");
        write_file(&dest.join("photos/old/kept.jpg"), b"before");
        let before = files_below(&root);
        let undo = UndoState::default();

        let pasted = paste_recorded(&undo, &sources, &dest, "overwrite", mode).unwrap();
        let photos = dest.join("photos").to_string_lossy().into_owned();
        assert_eq!(pasted, [photos.clone(), photos]);
        assert_eq!(
            files_below(&dest.join("photos")),
            files([
                ("img.jpg", "2024"),
                ("img-1.jpg", "2025"),
                ("new/a.jpg", "2024 new"),
                ("new-1/a.jpg", "2025 new"),
                ("old/b.jpg", "2024 old"),
                ("old/kept.jpg", "before"),
                ("old-1", "2025 old"),
            ]),
            "{mode}"
        );

        undo.undo().unwrap();
        assert_eq!(files_below(&root), before, "{mode}, undone");
        fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn overwrite_keeps_both_when_the_destination_ignores_case() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    for mode in ["cut", "copy"] {
        let root = uniq_path("merge-ignoring-case");
        let (source, dest) = (root.join("source/docs"), root.join("dest"));
        write_file(&source.join("README"), b"upper");
        write_file(&source.join("readme"), b"lower");
        fs::create_dir_all(dest.join("docs")).unwrap();
        // FAT, exFAT and SMB lead both names to one file. A second link to the
        // first output looks the same to the paste.
        let merged = dest.join("docs");
        set_after_merge_item_test_hook(Some(Box::new(move |path| {
            let (done, other) = if path.ends_with("README") {
                ("README", "readme")
            } else {
                ("readme", "README")
            };
            let _ = fs::hard_link(merged.join(done), merged.join(other));
        })));
        let result = paste_paths(&[source], &dest, "overwrite", mode);
        set_after_merge_item_test_hook(None);
        result.unwrap();
        let delivered = files_below(&dest.join("docs"));
        fs::remove_dir_all(&root).unwrap();
        for content in ["upper", "lower"] {
            assert!(
                delivered.values().any(|value| value == content),
                "{mode}: {delivered:?}"
            );
        }
        assert!(
            delivered.contains_key("README-1") || delivered.contains_key("readme-1"),
            "{mode}: {delivered:?}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_output_is_recognised_after_its_inode_number_changed() {
    use crate::clipboard::paste_record::Placed;
    let root = uniq_path("renumbered-output");
    let output = root.join("movie.mkv");
    let mut paste = PasteRecord::new(ClipboardMode::Copy);
    write_file(&output, b"first");
    paste.record(&output, Placed::Created);
    // FAT and exFAT do this when the file leaves the cache.
    let renumbered = root.join("renumbered");
    write_file(&renumbered, b"first");
    fs::rename(&renumbered, &output).unwrap();
    let alias = root.join("MOVIE.mkv");
    let unrelated_alias = paste.placed(&alias);
    fs::hard_link(&output, &alias).unwrap();
    let found = [&output, &alias].map(|path| paste.placed(path));
    let other = paste.placed(&root);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(unrelated_alias, None);
    assert_eq!(found, [Some(Placed::Created); 2]);
    assert_eq!(other, None);
}

#[test]
fn a_selected_item_that_the_same_paste_replaced_is_not_pasted_instead() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    for mode in ["cut", "copy"] {
        let root = uniq_path("replaced-source");
        let dest = root.join("dest");
        write_file(&root.join("other/notes/todo.txt"), b"other todo");
        write_file(&dest.join("notes/todo.txt"), b"own todo");
        let before = files_below(&root);
        let sources = [root.join("other/notes"), dest.join("notes/todo.txt")];
        let error = paste_paths(&sources, &dest, "overwrite", mode).unwrap_err();
        let after = files_below(&root);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(error.code(), ClipboardErrorCode::InvalidInput);
        assert_eq!(after, before, "{mode}: {error}");
    }
}

#[test]
fn numbering_continues_past_fifty_taken_names() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("many-numbered-names");
    let (source, dest) = (root.join("report.txt"), root.join("dest"));
    write_file(&source, b"new");
    write_file(&dest.join("report.txt"), b"old");
    for number in 1..=120 {
        write_file(&dest.join(format!("report-{number}.txt")), b"old");
    }
    let pasted = paste_paths(&[source], &dest, "rename", "copy");
    let content = fs::read(dest.join("report-121.txt"));
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        pasted.unwrap(),
        [dest.join("report-121.txt").to_string_lossy()]
    );
    assert_eq!(content.unwrap(), b"new");
}

#[test]
fn numbered_names_fit_and_keep_their_extension() {
    let numbered = |name: String, number| {
        let path = rename_candidate(&Path::new("/folder").join(&name), number);
        assert_eq!(path.parent(), Some(Path::new("/folder")));
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        assert!(name.len() <= 255, "{} bytes: {name}", name.len());
        name
    };
    let a = |count| "a".repeat(count);
    assert_eq!(
        numbered(a(251) + ".txt", 1),
        a(249) + "-1.txt",
        "full length"
    );
    assert_eq!(numbered(a(240) + ".txt", 9999), a(240) + "-9999.txt");
    assert_eq!(numbered(a(247) + ".tar.zst", 12), a(244) + "-12.tar.zst");
    assert_eq!(numbered(a(255), 1), a(253) + "-1");
    // 127 two-byte letters: half a letter would not be valid text.
    assert_eq!(numbered("ø".repeat(127), 1), "ø".repeat(126) + "-1");
    assert_eq!(numbered("日".repeat(85), 10), "日".repeat(84) + "-10");
    // A long part after a dot is no extension that has to survive.
    assert_eq!(
        numbered(format!("a.{}", a(253)), 100),
        format!("a.{}-100", a(249))
    );
    assert_eq!(
        numbered(format!("ab.{}", a(250)), 1),
        format!("ab-1.{}", a(250)),
        "just fits"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_name_of_the_longest_length_can_be_pasted_twice() {
    use std::os::unix::ffi::OsStringExt;
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("longest-name");
    let (source, dest) = (root.join("source"), root.join("dest"));
    let name = format!("{}.txt", "å".repeat(125));
    write_file(&source.join(&name), b"new");
    write_file(&dest.join(&name), b"old");
    let pasted = paste_paths(&[source.join(&name)], &dest, "rename", "copy");
    let count = fs::read_dir(&dest).unwrap().count();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        pasted.unwrap(),
        [dest
            .join(format!("{}-1.txt", "å".repeat(124)))
            .to_string_lossy()]
    );
    assert_eq!(count, 2);

    // Names inside merged folders need not be readable text.
    let raw = |bytes: &[u8]| Path::new("/folder").join(OsString::from_vec(bytes.to_vec()));
    assert_eq!(
        rename_candidate(&raw(b"\xffraw.txt"), 1),
        raw(b"\xffraw-1.txt")
    );
    assert_eq!(rename_candidate(&raw(b"a.\xff"), 2), raw(b"a.\xff-2"));
}

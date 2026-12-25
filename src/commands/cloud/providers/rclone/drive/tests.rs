use super::*;
use crate::commands::cloud::{
    clear_cloud_provider_kind_overrides_for_tests, set_cloud_provider_kind_override_for_tests,
};
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

struct Fixture {
    base: PathBuf,
    provider: RcloneCloudProvider,
    rows: Arc<Mutex<HashMap<String, Value>>>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    request_urls: Arc<Mutex<Vec<String>>>,
    /// Refusals for the next requests, instead of an answer.
    refusals: Arc<Mutex<VecDeque<(u16, Value)>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Fixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let base = std::env::temp_dir().join(format!(
            "browsey-drive-ids-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&base).unwrap();
        let binary = base.join("rclone");
        fs::write(&binary, r#"#!/usr/bin/env python3
import sys,json,pathlib,urllib.request
args=sys.argv[1:]
if 'version' in args: print('rclone v1.75.1');sys.exit()
if 'listremotes' in args: print('Generated:');sys.exit()
if 'config' in args and 'dump' in args: print(json.dumps({'Generated':{'type':'drive'}}));sys.exit()
if 'backend' in args:
 i=args.index('--') if '--' in args else args.index('backend')
 command=args[i+1];remote,ident,destination=args[i+2:i+5]
 if command=='copyid':
  values={'fileA':b'A'*24,'fileB':b'B'*47,'-dashID':b'D'*12}
  if ident not in values: sys.stderr.write('File not found');sys.exit(3)
  pathlib.Path(destination).write_bytes(values[ident]);sys.exit()
 if command=='moveid':
  endpoint=pathlib.Path(__file__).with_name('endpoint').read_text()
  name=destination.rsplit(':',1)[-1].rsplit('/',1)[-1]
  request=urllib.request.Request(endpoint+'/'+ident,data=json.dumps({'name':name}).encode(),method='PATCH',headers={'Content-Type':'application/json'})
  with urllib.request.urlopen(request) as response: response.read()
  if '--error-on-no-transfer' in args:sys.exit(9)
  sys.exit()
if 'lsjson' in args:
 spec=args[args.index('lsjson')+1]
 if '--stat' in args:
  print(json.dumps({'Name':'destination.txt','Size':11,'IsDir':False}));sys.exit()
 rows=[{'ID':'fileA','Name':'same.txt','Path':'same.txt','Size':24,'IsDir':False},{'ID':'fileB','Name':'same.txt','Path':'same.txt','Size':47,'IsDir':False}]
 if 'root_folder_id=folderA' not in spec: rows=[]
 print(json.dumps(rows));sys.exit()
sys.stderr.write('Unsupported fixture command');sys.exit(3)
"#).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let provider = RcloneCloudProvider::new(RcloneCli::new(binary));
        set_cloud_provider_kind_override_for_tests("Generated", CloudProviderKind::Gdrive);
        let rows = Arc::new(Mutex::new(HashMap::from([
            (
                "fileA".to_owned(),
                json!({"id":"fileA","name":"same.txt","mimeType":"text/plain","size":"24","parents":["folderA"],"trashed":false}),
            ),
            (
                "fileB".to_owned(),
                json!({"id":"fileB","name":"same.txt","mimeType":"text/plain","size":"47","parents":["folderA"],"trashed":false}),
            ),
            (
                "folderA".to_owned(),
                json!({"id":"folderA","name":"dupes","mimeType":"application/vnd.google-apps.folder","parents":["rootID"],"trashed":false}),
            ),
            (
                "folderB".to_owned(),
                json!({"id":"folderB","name":"dupes","mimeType":"application/vnd.google-apps.folder","parents":["rootID"],"trashed":false}),
            ),
            (
                "root".to_owned(),
                json!({"id":"rootID","name":"My Drive","mimeType":"application/vnd.google-apps.folder","trashed":false}),
            ),
            (
                "linkID".to_owned(),
                json!({"id":"linkID","name":"shortcut.txt","mimeType":"application/vnd.google-apps.shortcut","shortcutDetails":{"targetId":"fileB"},"parents":["folderA"],"trashed":false}),
            ),
        ])));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let request_urls = Arc::new(Mutex::new(Vec::new()));
        let refusals: Arc<Mutex<VecDeque<(u16, Value)>>> = Arc::default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        fs::write(
            base.join("endpoint"),
            format!("http://{address}/drive/v3/files"),
        )
        .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (server_rows, server_requests, server_stop) =
            (rows.clone(), requests.clone(), stop.clone());
        let server_urls = request_urls.clone();
        let server_refusals = refusals.clone();
        let thread = thread::spawn(move || {
            while !server_stop.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(v) => v,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 4096];
                let split = loop {
                    let n = stream.read(&mut buffer).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buffer[..n]);
                    if let Some(i) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&bytes[..split]);
                let mut start = headers.lines().next().unwrap().split_whitespace();
                let method = start.next().unwrap().to_owned();
                let url = start.next().unwrap().to_owned();
                server_urls.lock().unwrap().push(url.clone());
                let length: usize = headers
                    .lines()
                    .find_map(|s| {
                        s.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                while bytes.len() < split + length {
                    let n = stream.read(&mut buffer).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buffer[..n]);
                }
                let (path_only, query_part) = url.split_once('?').unwrap_or((&url, ""));
                let id = path_only.rsplit('/').next().unwrap().to_owned();
                server_requests
                    .lock()
                    .unwrap()
                    .push((method.clone(), id.clone()));
                let mut rows = server_rows.lock().unwrap();
                let refusal = server_refusals.lock().unwrap().pop_front();
                let (status, body) = if let Some((status, body)) = refusal {
                    (status, body.to_string())
                } else if method == "GET" && path_only == "/drive/v3/files" {
                    let parent_query = url::form_urlencoded::parse(query_part.as_bytes())
                        .find(|(k, _)| k == "q")
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_default();
                    let matching: Vec<Value> = rows
                        .values()
                        .filter(|row| {
                            row.get("trashed").and_then(Value::as_bool) != Some(true)
                                && row.get("parents").and_then(Value::as_array).is_some_and(
                                    |parents| {
                                        parents.iter().any(|p| {
                                            p.as_str().is_some_and(|pid| {
                                                parent_query
                                                    .contains(&format!("'{pid}' in parents"))
                                            })
                                        })
                                    },
                                )
                        })
                        .map(|row| json!({"id": row["id"]}))
                        .collect();
                    (200, json!({"files": matching}).to_string())
                } else if method == "DELETE" {
                    rows.remove(&id);
                    (204, String::new())
                } else if let Some(row) = rows.get_mut(&id) {
                    if method == "PATCH" {
                        let patch: Value =
                            serde_json::from_slice(&bytes[split..split + length]).unwrap();
                        for (key, value) in patch.as_object().unwrap() {
                            row[key] = value.clone();
                        }
                    }
                    (200, row.to_string())
                } else {
                    (404, "{}".to_owned())
                };
                write!(stream, "HTTP/1.1 {status} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        API_BASE.with(|v| *v.borrow_mut() = Some(format!("http://{address}/drive/v3/files")));
        AUTH.get_or_init(Default::default).lock().unwrap().insert(
            (provider.cli.binary().to_os_string(), "Generated".to_owned()),
            Arc::new(Auth {
                token: Zeroizing::new("fixture-token".into()),
                expires: chrono::Utc::now().timestamp() + 3600,
                root_id: "root".into(),
                default_encoding: true,
            }),
        );
        Self {
            base,
            provider,
            rows,
            requests,
            request_urls,
            refusals,
            stop,
            thread: Some(thread),
        }
    }
    /// An rclone that notes its calls, lists `tree` for any folder, finds nothing at
    /// a destination, and reports success for everything else.
    fn record_rclone(&self, tree: &Value) {
        set_cloud_provider_kind_override_for_tests("Work", CloudProviderKind::Onedrive);
        fs::write(self.base.join("tree.json"), tree.to_string()).unwrap();
        fs::write(
            self.base.join("rclone"),
            r#"#!/usr/bin/env python3
import sys,json,pathlib
args,base=sys.argv[1:],pathlib.Path(__file__).parent
with (base/'calls').open('a') as log: log.write(' '.join(args)+'\n')
if 'version' in args: print('rclone v1.75.1')
elif 'config' in args: print(json.dumps({'Generated':{'type':'drive'}}))
elif '--stat' in args: sys.stderr.write('directory not found');sys.exit(3)
elif 'lsjson' in args: print((base/'tree.json').read_text())
"#,
        )
        .unwrap();
    }
    fn calls(&self) -> String {
        fs::read_to_string(self.base.join("calls")).unwrap_or_default()
    }
    fn insert(&self, id: &str, row: Value) {
        self.rows.lock().unwrap().insert(id.to_owned(), row);
    }
    /// A sheet, listed by rclone under the name of its Office export.
    fn sheet(&self) -> CloudPath {
        self.insert(
            "sheetID",
            json!({"id":"sheetID","name":"Budget","mimeType":"application/vnd.google-apps.spreadsheet",
                "parents":["folderA"],"trashed":false}),
        );
        self.folder("folderA")
            .child_path("Budget.xlsx")
            .unwrap()
            .with_drive_id("sheetID")
            .unwrap()
    }
    fn only_read(&self) -> bool {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method == "GET")
    }
    fn folder(&self, id: &str) -> CloudPath {
        CloudPath::parse("rclone://Generated/dupes")
            .unwrap()
            .with_drive_id(id)
            .unwrap()
    }
    fn file(&self, id: &str) -> CloudPath {
        self.folder("folderA")
            .child_path("same.txt")
            .unwrap()
            .with_drive_id(id)
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
        API_BASE.with(|v| *v.borrow_mut() = None);
        clear_cloud_provider_kind_overrides_for_tests();
        AUTH.get().unwrap().lock().unwrap().remove(&(
            self.provider.cli.binary().to_os_string(),
            "Generated".to_owned(),
        ));
        fs::remove_dir_all(&self.base).unwrap();
    }
}

#[test]
fn query_parameters_preserve_unicode_symbols_empty_values_and_repeated_keys() {
    let f = Fixture::new();
    f.provider
        .drive_request(
            &f.file("fileA"),
            "fileA",
            Method::GET,
            None,
            &[
                ("q", "navn blå +&=%/?#".into()),
                ("empty", String::new()),
                ("q", "andre".into()),
            ],
            None,
        )
        .unwrap();
    // Assert the wire request rather than decoding it with the same URL library.
    assert_eq!(
        f.request_urls.lock().unwrap().as_slice(),
        [concat!(
            "/drive/v3/files/fileA?supportsAllDrives=true&fields=",
            "id%2Cname%2CmimeType%2Csize%2CmodifiedTime%2Cparents%2Ctrashed%2CshortcutDetails",
            "&q=navn+bl%C3%A5+%2B%26%3D%25%2F%3F%23&empty=&q=andre",
        )]
    );
}

#[test]
fn duplicate_listing_and_download_preserve_each_selected_object() {
    let f = Fixture::new();
    let list = f
        .provider
        .list_dir_with_read_options(
            &f.folder("folderA"),
            RcloneReadOptions {
                backend: RcloneReadBackend::CliOnly,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(list.len(), 2);
    assert_ne!(list[0].path, list[1].path);
    for (id, size, byte) in [("fileA", 24, b'A'), ("fileB", 47, b'B')] {
        let path = f.file(id);
        assert_eq!(
            f.provider.stat_path(&path).unwrap().unwrap().size,
            Some(size)
        );
        let out = f.base.join(id);
        f.provider.download_file(&path, &out, None).unwrap();
        assert_eq!(fs::read(out).unwrap(), vec![byte; size as usize]);
    }
    assert!(f.rows.lock().unwrap().contains_key("fileA"));
    assert!(f.rows.lock().unwrap().contains_key("fileB"));
}
#[test]
fn renaming_and_trashing_one_duplicate_never_changes_its_neighbor() {
    let f = Fixture::new();
    let source = f.file("fileA");
    let target = f.folder("folderA").child_path("renamed.txt").unwrap();
    f.provider
        .move_entry(&source, &target, false, false, None)
        .unwrap();
    assert_eq!(f.rows.lock().unwrap()["fileA"]["name"], "renamed.txt");
    assert_eq!(f.rows.lock().unwrap()["fileB"]["name"], "same.txt");
    f.provider.trash_entry(&source, None).unwrap();
    let rows = f.rows.lock().unwrap();
    assert_eq!(rows["fileA"]["trashed"], true);
    assert_eq!(rows["fileB"]["trashed"], false);
}
#[test]
fn duplicate_folder_deletion_and_shortcut_trash_address_only_selected_ids() {
    let f = Fixture::new();
    f.provider
        .delete_dir_recursive(&f.folder("folderA"), None)
        .unwrap();
    assert!(!f.rows.lock().unwrap().contains_key("folderA"));
    assert!(f.rows.lock().unwrap().contains_key("folderB"));
    let link = CloudPath::parse("rclone://Generated/shortcut.txt")
        .unwrap()
        .with_drive_id("fileB\tlinkID")
        .unwrap();
    f.provider.trash_entry(&link, None).unwrap();
    assert_eq!(f.rows.lock().unwrap()["linkID"]["trashed"], true);
    assert_eq!(f.rows.lock().unwrap()["fileB"]["trashed"], false);
    assert!(!f
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(method, id)| method != "GET" && id == "fileB"));
}
#[test]
fn disappeared_id_and_cancelled_delete_never_fall_back_to_name() {
    let f = Fixture::new();
    f.rows.lock().unwrap().remove("fileA");
    assert!(f.provider.stat_path(&f.file("fileA")).unwrap().is_none());
    assert!(f.provider.delete_file(&f.file("fileA"), None).is_err());
    let cancel = AtomicBool::new(true);
    assert!(f
        .provider
        .delete_file(&f.file("fileB"), Some(&cancel))
        .is_err());
    assert!(f.rows.lock().unwrap().contains_key("fileB"));
    assert!(!f
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(method, _)| method != "GET"));
}
#[test]
fn legacy_ambiguous_name_is_refused_and_tree_bulk_copy_is_refused_before_write() {
    let f = Fixture::new();
    let legacy = f.folder("folderA").child_path("same.txt").unwrap();
    assert!(f.provider.stat_path(&legacy).is_err());
    assert!(f
        .provider
        .ensure_drive_tree_unambiguous(&f.folder("folderA"), None)
        .is_err());
    assert!(!f
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(method, _)| method != "GET"));
}

#[test]
fn ambiguous_existing_file_overwrite_is_refused_even_with_selected_id() {
    let f = Fixture::new();
    assert!(f
        .provider
        .ensure_drive_file_destination_unambiguous(&f.file("fileA"), None)
        .is_err());
    assert!(f
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|(method, _)| method == "GET"));
}

#[test]
fn identical_folder_names_navigate_and_rename_by_selected_id() {
    let f = Fixture::new();
    assert_eq!(f.provider.list_dir(&f.folder("folderA")).unwrap().len(), 2);
    assert!(f
        .provider
        .list_dir(&f.folder("folderB"))
        .unwrap()
        .is_empty());
    let destination = CloudPath::parse("rclone://Generated/renamed-folder").unwrap();
    f.provider
        .move_entry(&f.folder("folderB"), &destination, false, false, None)
        .unwrap();
    let rows = f.rows.lock().unwrap();
    assert_eq!(rows["folderB"]["name"], "renamed-folder");
    assert_eq!(rows["folderA"]["name"], "dupes");
    assert_eq!(rows["fileA"]["parents"], json!(["folderA"]));
}

#[test]
fn advanced_rename_accepts_two_same_name_sources_with_distinct_ids() {
    let f = Fixture::new();
    let result = crate::commands::cloud::batch_rename::rename_batch(
        &f.provider,
        vec![
            crate::commands::rename::RenameEntryRequest {
                path: f.file("fileA").to_string(),
                new_name: "A.txt".into(),
            },
            crate::commands::rename::RenameEntryRequest {
                path: f.file("fileB").to_string(),
                new_name: "B.txt".into(),
            },
        ],
    )
    .unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.renamed.len(), 2);
    let rows = f.rows.lock().unwrap();
    assert_eq!(rows["fileA"]["name"], "A.txt");
    assert_eq!(rows["fileB"]["name"], "B.txt");
}

#[test]
fn rclone_only_authentication_keeps_selected_id_reads_and_refuses_direct_mutations() {
    let f = Fixture::new();
    AUTH.get().unwrap().lock().unwrap().remove(&(
        f.provider.cli.binary().to_os_string(),
        "Generated".to_owned(),
    ));
    let selected = f.file("fileB");
    let entry = f.provider.stat_path(&selected).unwrap().unwrap();
    assert_eq!(entry.size, Some(47));
    assert_eq!(entry.path, selected.to_string());
    let out = f.base.join("service-account-download");
    f.provider.download_file(&selected, &out, None).unwrap();
    assert_eq!(fs::read(out).unwrap(), vec![b'B'; 47]);
    let err = f.provider.delete_file(&selected, None).unwrap_err();
    assert_eq!(err.code(), CloudCommandErrorCode::Unsupported);
    assert!(f.requests.lock().unwrap().is_empty());
    assert_eq!(f.rows.lock().unwrap()["fileB"]["trashed"], false);
}

#[test]
fn drive_references_cannot_scope_writes_on_another_provider() {
    let f = Fixture::new();
    set_cloud_provider_kind_override_for_tests("Generated", CloudProviderKind::Onedrive);
    let dir = f.folder("folderA");
    let new_dir = dir.child_path("new-folder").unwrap();
    for result in [
        f.provider.ensure_drive_tree_unambiguous(&dir, None),
        f.provider
            .ensure_drive_file_destination_unambiguous(&f.file("fileA"), None),
        f.provider.mkdir(&new_dir, None),
    ] {
        assert_eq!(
            result.unwrap_err().code(),
            CloudCommandErrorCode::InvalidPath
        );
    }
    assert!(f.requests.lock().unwrap().is_empty());
}

#[test]
fn stale_selected_destination_never_creates_a_replacement_by_name() {
    let f = Fixture::new();
    let stale = f
        .folder("folderA")
        .child_path("old-name.txt")
        .unwrap()
        .with_drive_id("fileB")
        .unwrap();
    let err = f
        .provider
        .ensure_drive_file_destination_unambiguous(&stale, None)
        .unwrap_err();
    assert_eq!(err.code(), CloudCommandErrorCode::NotFound);
    let missing = f.file("gone");
    let err = f
        .provider
        .copy_entry(&f.file("fileA"), &missing, true, false, None)
        .unwrap_err();
    assert_eq!(err.code(), CloudCommandErrorCode::NotFound);
    assert!(f
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|(method, _)| method == "GET"));
}

#[test]
fn duplicate_source_overwrite_is_refused_before_creating_another_destination_object() {
    let f = Fixture::new();
    set_cloud_provider_kind_override_for_tests("Other", CloudProviderKind::Onedrive);
    let destination = CloudPath::parse("rclone://Other/destination.txt").unwrap();
    let err = f
        .provider
        .copy_entry(&f.file("fileA"), &destination, true, false, None)
        .unwrap_err();
    assert_eq!(err.code(), CloudCommandErrorCode::Unsupported);
    assert!(f
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|(method, _)| method == "GET"));
    assert_eq!(f.rows.lock().unwrap()["fileA"]["name"], "same.txt");
}

#[test]
fn folder_names_decode_rclone_standard_escaping_without_decoding_quoted_symbols() {
    assert_eq!(decode_standard_name("Bilder æøå／2026"), "Bilder æøå/2026");
    assert_eq!(decode_standard_name("‛／ ‛‛ ‛␡ ‛␁"), "／ ‛ ␡ ␁");
    assert_eq!(decode_standard_name("␁␡"), "\u{1}\u{7f}");
    assert_eq!(decode_standard_name("‛．"), "．");
    assert_eq!(default_drive_name("‛／ ‛‛ ‛␀"), "／ ‛‛ ‛␀");
    assert_eq!(default_drive_name("␀"), "␀");
}

#[test]
fn delete_dir_empty_queries_drive_api_and_refuses_non_empty_folder_even_when_rclone_lists_empty() {
    let f = Fixture::new();
    // Insert a native Google Doc under folderB. The fake rclone lsjson for folderB
    // returns `[]`, so only a direct Drive API `files.list` query detects it.
    f.rows.lock().unwrap().insert(
        "hiddenDoc".to_owned(),
        json!({
            "id": "hiddenDoc",
            "name": "Hidden Doc",
            "mimeType": "application/vnd.google-apps.document",
            "parents": ["folderB"],
            "trashed": false
        }),
    );
    let err = f
        .provider
        .delete_dir_empty(&f.folder("folderB"), None)
        .expect_err("non-empty Drive folder must not be deleted");
    assert_eq!(err.code(), CloudCommandErrorCode::DestinationExists);
    assert!(f.rows.lock().unwrap().contains_key("folderB"));

    // Once the child is trashed, Drive API reports no non-trashed children. The
    // folder follows it to the trash, where both can still be restored.
    f.rows.lock().unwrap().get_mut("hiddenDoc").unwrap()["trashed"] = json!(true);
    f.provider
        .delete_dir_empty(&f.folder("folderB"), None)
        .expect("empty Drive folder should be removed");
    assert_eq!(f.rows.lock().unwrap()["folderB"]["trashed"], true);
    assert!(f.rows.lock().unwrap().contains_key("hiddenDoc"));
}

#[test]
fn drive_download_handles_leading_dash_object_id_safely() {
    let f = Fixture::new();
    let dash_path = f.file("-dashID");
    let out = f.base.join("dash-out");
    f.provider
        .download_file(&dash_path, &out, None)
        .expect("leading-dash ID must be passed after `--`");
    assert_eq!(fs::read(out).unwrap(), vec![b'D'; 12]);
}

#[test]
fn removing_an_emptied_folder_keeps_its_trashed_files_recoverable() {
    let f = Fixture::new();
    f.rows.lock().unwrap().insert(
        "trashedSheet".to_owned(),
        json!({"id":"trashedSheet",
        "name":"Budget","mimeType":"application/vnd.google-apps.spreadsheet",
        "parents":["folderB"],"trashed":true}),
    );
    f.provider
        .delete_dir_empty(&f.folder("folderB"), None)
        .expect("emptied folder is removed");
    // files.delete on a folder also deletes its trashed descendants.
    assert!(f
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|(method, _)| method != "DELETE"));
    assert_eq!(f.rows.lock().unwrap()["folderB"]["trashed"], true);
}

#[test]
fn moving_a_tree_out_of_drive_refuses_nested_folder_shortcuts() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    set_cloud_provider_kind_override_for_tests("Work", CloudProviderKind::Onedrive);
    let binary = f.base.join("rclone");
    fs::write(
        &binary,
        r#"#!/usr/bin/env python3
import sys,json,pathlib
args=sys.argv[1:]
with pathlib.Path(__file__).with_name('calls').open('a') as log: log.write(' '.join(args)+'\n')
if 'version' in args: print('rclone v1.75.1')
elif '--stat' in args: sys.stderr.write('directory not found');sys.exit(3)
elif 'lsjson' in args:
 print(json.dumps([{'ID':'sharedID\tlinkID','Name':'Team','Path':'Team','IsDir':True,'Size':-1},
  {'ID':'sharedFile','Name':'plan.txt','Path':'Team/plan.txt','IsDir':False,'Size':4}]))
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let result = f.provider.move_entry(
        &f.folder("folderA"),
        &CloudPath::parse("rclone://Work/dupes").unwrap(),
        false,
        true,
        None,
    );
    let calls = fs::read_to_string(f.base.join("calls")).unwrap();
    assert!(
        !calls.lines().any(|line| line.contains(" move ")),
        "linked files must stay:\n{calls}"
    );
    assert!(result.is_err());
}

#[test]
fn single_file_from_another_provider_moves_into_a_drive_folder() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    set_cloud_provider_kind_override_for_tests("Work", CloudProviderKind::Onedrive);
    let binary = f.base.join("rclone");
    fs::write(&binary, r#"#!/usr/bin/env python3
import sys,json,pathlib
args=sys.argv[1:]
if 'version' in args: print('rclone v1.75.1');sys.exit()
if 'lsjson' in args:
 print(json.dumps({'Name':'report.txt','Size':3,'IsDir':False}) if '--stat' in args else '[]');sys.exit()
if 'moveto' in args:
 # Only `rclone move` knows the empty-directory flags.
 if any(a.endswith('-empty-src-dirs') for a in args): sys.stderr.write('Error: unknown flag');sys.exit(2)
 pathlib.Path(__file__).with_name('moved').write_text(' '.join(args));sys.exit()
sys.exit(3)
"#).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    f.provider
        .move_entry(
            &CloudPath::parse("rclone://Work/report.txt").unwrap(),
            &f.folder("folderB").child_path("report.txt").unwrap(),
            false,
            true,
            None,
        )
        .expect("moving one OneDrive file into a Google Drive folder");
    assert!(f.base.join("moved").exists());
}

#[test]
fn a_native_document_is_refused_before_it_leaves_drive() {
    let f = Fixture::new();
    f.record_rclone(&json!([]));
    let sheet = f.sheet();
    let outside = CloudPath::parse("rclone://Work/Budget.xlsx").unwrap();
    for result in [
        f.provider.ensure_movable_out_of_drive(&sheet, None),
        f.provider.move_entry(&sheet, &outside, false, true, None),
        f.provider.move_entry(&sheet, &outside, true, true, None),
    ] {
        let error = result.unwrap_err();
        assert_eq!(error.code(), CloudCommandErrorCode::Unsupported);
        assert!(error.message().contains("\"Budget.xlsx\""), "{error}");
        assert!(error.message().contains("Copy it instead"), "{error}");
    }
    assert!(f.only_read());
    assert!(!f.calls().contains("moveid") && !f.calls().contains("moveto"));

    // Neither an ordinary file nor a shortcut to a document loses anything.
    let link = sheet.with_drive_id("sheetID\tlinkID").unwrap();
    for path in [f.file("fileA"), link] {
        f.provider.ensure_movable_out_of_drive(&path, None).unwrap();
    }
}

#[test]
fn a_folder_with_a_native_document_is_refused_before_it_leaves_drive() {
    let f = Fixture::new();
    let outside = CloudPath::parse("rclone://Work/dupes").unwrap();
    f.record_rclone(&json!([
        {"ID":"a","Path":"Reports","IsDir":true,"Size":-1,"MimeType":"inode/directory"},
        {"ID":"b","Path":"Reports/Budget","IsDir":false,"Size":-1,
            "MimeType":"application/vnd.google-apps.spreadsheet"}]));
    let error = f
        .provider
        .move_entry(&f.folder("folderA"), &outside, false, true, None)
        .unwrap_err();
    assert_eq!(error.code(), CloudCommandErrorCode::Unsupported);
    assert!(error.message().contains("\"Reports/Budget\""), "{error}");
    let calls = f.calls();
    // Without this, rclone leaves out documents it cannot export, such as forms.
    assert!(calls.contains("--drive-show-all-gdocs"), "{calls}");
    assert!(!calls.contains(" move ") && f.only_read());

    // Shortcuts to single files are fine, also when they point to a document.
    f.record_rclone(&json!([
        {"ID":"c","Path":"plan.txt","IsDir":false,"Size":4,"MimeType":"text/plain"},
        {"ID":"b\ts","Path":"link","IsDir":false,"Size":-1,
            "MimeType":"application/vnd.google-apps.document"}]));
    f.provider
        .ensure_movable_out_of_drive(&f.folder("folderA"), None)
        .unwrap();
}

#[test]
fn merging_folders_within_drive_keeps_documents_and_linked_folders() {
    let f = Fixture::new();
    f.record_rclone(&json!([
        {"ID":"t\ts","Path":"Team","IsDir":true,"Size":-1}]));
    let merge = || {
        f.provider
            .move_entry(&f.folder("folderA"), &f.folder("folderB"), true, true, None)
    };
    let error = merge().unwrap_err();
    assert_eq!(error.code(), CloudCommandErrorCode::Unsupported);
    assert!(error.message().contains("\"Team\""), "{error}");
    assert!(!f.calls().contains(" move ") && f.only_read());

    // Google moves its own documents as they are.
    f.record_rclone(&json!([
        {"ID":"b","Path":"Budget.xlsx","IsDir":false,"Size":-1,
            "MimeType":"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"}]));
    let children: Vec<_> = ["fileA", "fileB", "linkID"]
        .into_iter()
        .filter_map(|id| f.rows.lock().unwrap().remove(id))
        .collect();
    assert_eq!(children.len(), 3);
    merge().unwrap();
    let calls = f.calls();
    assert!(!calls.contains("--drive-show-all-gdocs"), "{calls}");
    assert!(
        calls
            .lines()
            .any(|call| call.contains(" move ") && call.contains("--drive-use-trash=true")),
        "{calls}"
    );
    assert_eq!(f.rows.lock().unwrap()["folderA"]["trashed"], true);
}

#[test]
fn documents_are_recognized_without_an_oauth_token() {
    let f = Fixture::new();
    f.record_rclone(&json!([
        {"ID":"sheetID","Path":"Budget","Name":"Budget","IsDir":false,"Size":-1,
            "MimeType":"application/vnd.google-apps.spreadsheet"},
        {"ID":"fileA","Path":"same.txt","Name":"same.txt","IsDir":false,"Size":24,
            "MimeType":"text/plain"}]));
    let sheet = f.sheet();
    AUTH.get().unwrap().lock().unwrap().remove(&(
        f.provider.cli.binary().to_os_string(),
        "Generated".to_owned(),
    ));
    assert_eq!(
        f.provider
            .ensure_movable_out_of_drive(&sheet, None)
            .unwrap_err()
            .code(),
        CloudCommandErrorCode::Unsupported
    );
    f.provider
        .ensure_movable_out_of_drive(&f.file("fileA"), None)
        .unwrap();
    let missing = f.file("gone");
    assert_eq!(
        f.provider
            .ensure_movable_out_of_drive(&missing, None)
            .unwrap_err()
            .code(),
        CloudCommandErrorCode::NotFound
    );
    assert!(f.requests.lock().unwrap().is_empty());
}

#[test]
fn a_file_that_leaves_drive_goes_to_its_trash() {
    let f = Fixture::new();
    f.record_rclone(&json!([]));
    f.provider
        .move_entry(
            &f.file("fileA"),
            &CloudPath::parse("rclone://Work/same.txt").unwrap(),
            false,
            true,
            None,
        )
        .unwrap();
    let calls = f.calls();
    let moved = calls
        .lines()
        .find(|call| call.contains("moveid Generated: fileA Work:same.txt"))
        .unwrap_or_else(|| panic!("{calls}"));
    assert!(moved.contains("--drive-use-trash=true"), "{moved}");
    assert!(moved.contains("--onedrive-hard-delete=false"), "{moved}");
}

#[test]
fn the_source_of_a_finished_move_goes_to_drive_trash_by_its_id() {
    let f = Fixture::new();
    f.provider
        .remove_moved_source(&f.file("fileA"), false, None)
        .unwrap();
    assert_eq!(f.rows.lock().unwrap()["fileA"]["trashed"], true);
    assert_eq!(f.rows.lock().unwrap()["fileB"]["trashed"], false);
    // Already gone is as good as removed.
    f.provider
        .remove_moved_source(&f.file("fileA"), false, None)
        .unwrap();

    let error = f
        .provider
        .remove_moved_source(&f.folder("folderA"), true, None)
        .expect_err("fileB is still in it");
    assert_eq!(error.code(), CloudCommandErrorCode::DestinationExists);
    assert_eq!(f.rows.lock().unwrap()["folderA"]["trashed"], false);

    // A shortcut to that folder goes alone.
    let link = f.folder("folderA\tlinkID");
    f.provider.remove_moved_source(&link, true, None).unwrap();
    assert_eq!(f.rows.lock().unwrap()["linkID"]["trashed"], true);
    assert_eq!(f.rows.lock().unwrap()["folderA"]["trashed"], false);
    assert!(f
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|(method, _)| method != "DELETE"));
}

fn limit(reason: &str) -> (u16, Value) {
    (
        403,
        json!({"error":{"code":403,"message":"refused","errors":[
            {"domain":"usageLimits","reason":reason,"message":"refused"}]}}),
    )
}

#[test]
fn a_request_refused_for_its_rate_is_repeated_and_a_missing_right_is_not() {
    let f = Fixture::new();
    let file = f.file("fileA");
    f.refusals.lock().unwrap().extend([
        limit("userRateLimitExceeded"),
        (429, json!({})),
        limit("rateLimitExceeded"),
    ]);
    // The metadata request is refused three times, then everything goes through.
    f.provider.trash_entry(&file, None).unwrap();
    assert_eq!(f.rows.lock().unwrap()["fileA"]["trashed"], true);
    assert_eq!(f.requests.lock().unwrap().len(), 5);

    f.requests.lock().unwrap().clear();
    let other = f.file("fileB");
    f.refusals
        .lock()
        .unwrap()
        .push_back(limit("insufficientFilePermissions"));
    assert_eq!(
        f.provider.trash_entry(&other, None).unwrap_err().code(),
        CloudCommandErrorCode::PermissionDenied
    );
    assert_eq!(f.requests.lock().unwrap().len(), 1);

    f.refusals
        .lock()
        .unwrap()
        .extend((0..4).map(|_| limit("rateLimitExceeded")));
    let error = f.provider.trash_entry(&other, None).unwrap_err();
    assert_eq!(error.code(), CloudCommandErrorCode::RateLimited);
    assert!(error.message().contains("wait a moment"), "{error}");
    assert_eq!(f.rows.lock().unwrap()["fileB"]["trashed"], false);
}

#[test]
fn a_new_download_never_replaces_a_file_that_exists_by_now() {
    let f = Fixture::new();
    let out = f.base.join("taken");
    fs::write(&out, b"the user's own").unwrap();
    let error = f
        .provider
        .download_new_file(&f.file("fileA"), &out, None)
        .unwrap_err();
    assert_eq!(error.code(), CloudCommandErrorCode::DestinationExists);
    assert_eq!(fs::read(out).unwrap(), b"the user's own");
}

#[test]
fn a_tree_with_names_that_rclone_takes_for_the_same_is_refused() {
    let f = Fixture::new();
    let binary = f.base.join("rclone");
    let mut script = fs::read_to_string(&binary).unwrap();
    for name in ["caf\u{e9}.txt", "cafe\u{301}.txt"] {
        script = script.replacen(
            "'Name':'same.txt','Path':'same.txt'",
            &format!("'Name':'{name}','Path':'{name}'"),
            1,
        );
    }
    fs::write(&binary, script).unwrap();
    let error = f
        .provider
        .ensure_drive_tree_unambiguous(&f.folder("folderA"), None)
        .unwrap_err();
    assert!(error.message().contains("identical names"), "{error}");
}

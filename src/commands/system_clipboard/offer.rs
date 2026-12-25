//! Offers copied files to other programs in every format they look for. `wl-copy` and
//! `xclip` can offer only one, and then most programs cannot tell that files were cut.
use super::{
    clipboard_write_target, is_wayland_session, read_wl_paste, run_wl_copy, run_xclip,
    should_avoid_wl_clipboard, GNOME_FILES, URI_LIST,
};
use gtk::{gdk, TargetEntry, TargetFlags};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};

/// Dolphin and other KDE programs read this beside the list of addresses.
const KDE_CUT: &str = "application/x-kde-cutselection";
const ANSWER_LIMIT: Duration = Duration::from_secs(1);

/// What another program is to offer when this one ends: the clipboard is empty without its owner.
struct Current {
    id: u64,
    action: &'static str,
    uris: Vec<String>,
}

static CURRENT: Mutex<Option<Current>> = Mutex::new(None);

fn current() -> MutexGuard<'static, Option<Current>> {
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Dropped with the offer, when another selection has taken its place.
struct Held(u64);

impl Drop for Held {
    fn drop(&mut self) {
        let mut current = current();
        if current.as_ref().is_some_and(|offer| offer.id == self.0) {
            *current = None;
        }
    }
}

fn formats(action: &str, uris: &[String]) -> Vec<(String, String)> {
    let lines = uris.join("\n");
    let cut = if action == "cut" { "1" } else { "0" };
    let mut formats = vec![
        (GNOME_FILES.to_owned(), format!("{action}\n{lines}")),
        (KDE_CUT.to_owned(), cut.to_owned()),
        (URI_LIST.to_owned(), uris.join("\r\n") + "\r\n"),
    ];
    // Text fields and terminals.
    for name in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"] {
        formats.push((name.to_owned(), lines.clone()));
    }
    formats
}

/// `false` when the desktop did not take the offer, and nothing has changed then.
pub(super) fn offer(app: &tauri::AppHandle, action: &'static str, uris: &[String]) -> bool {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let id = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let marker = format!("application/x-browsey-offer-{}-{id}", std::process::id());
    let mut formats = formats(action, uris);
    formats.push((marker.clone(), String::new()));
    let offered = Current {
        id,
        action,
        uris: uris.to_vec(),
    };
    let (sender, answer) = mpsc::channel();
    let posted = app.run_on_main_thread(move || {
        // Before the offer itself, which may be replaced at any moment from then on.
        *current() = Some(offered);
        let _ = sender.send(publish(formats, Held(id)));
    });
    if posted.is_err() || !answer.recv_timeout(ANSWER_LIMIT).unwrap_or(false) {
        drop(Held(id));
        return false;
    }
    // Wayland takes a selection only from the window that has the focus, and says nothing
    // when it refuses. On GNOME, looking would take the focus away.
    let refused = is_wayland_session()
        && !should_avoid_wl_clipboard()
        && matches!(
            read_wl_paste(&["--list-types"]),
            Ok(Some(types)) if !types.lines().any(|line| line.trim() == marker)
        );
    if refused {
        drop(Held(id));
    }
    !refused
}

fn publish(formats: Vec<(String, String)>, held: Held) -> bool {
    let targets: Vec<_> = (0..)
        .zip(&formats)
        .map(|(index, (name, _))| TargetEntry::new(name, TargetFlags::empty(), index))
        .collect();
    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_with_data(
        &targets,
        move |_, selection, index| {
            let _ = &held;
            if let Some((_, content)) = formats.get(index as usize) {
                selection.set(&selection.target(), 8, content.as_bytes());
            }
        },
    )
}

/// Keeps copied files on the clipboard when Browsey closes.
pub(crate) fn hand_over() {
    let Some(offer) = current().take() else {
        return;
    };
    let (mime, payload) = clipboard_write_target(offer.action, &offer.uris);
    let taken = !should_avoid_wl_clipboard() && run_wl_copy(mime, &payload).is_ok();
    if !taken && run_xclip(mime, &payload).is_err() {
        tracing::debug!("copied files are no longer on the clipboard after closing");
    }
}

#[cfg(test)]
mod tests {
    use super::super::{parse_gnome_payload, parse_uri_list};
    use super::*;
    use gtk::prelude::*;

    #[test]
    fn every_format_names_all_files_and_tells_a_cut_from_a_copy() {
        let uris = ["file:///tmp/first%20file", "file:///tmp/second"].map(str::to_owned);
        for (action, flag) in [("cut", "1"), ("copy", "0")] {
            let formats = formats(action, &uris);
            let of = |name: &str| {
                let format = formats.iter().find(|(format, _)| format == name);
                format.map(|(_, content)| content.as_str()).unwrap()
            };
            let read = parse_gnome_payload(of(GNOME_FILES)).unwrap().unwrap();
            assert_eq!(read.mode, action);
            assert_eq!(read.paths, ["/tmp/first file", "/tmp/second"]);
            assert_eq!(of(KDE_CUT), flag);
            // A comment is legal in this list, but some programs take it for a file.
            assert!(!of(URI_LIST).contains('#') && of(URI_LIST).ends_with("\r\n"));
            assert_eq!(
                parse_uri_list(of(URI_LIST)).unwrap().unwrap().paths,
                read.paths
            );
            assert_eq!(of("text/plain").lines().collect::<Vec<_>>(), uris);
        }
    }

    #[test]
    #[ignore = "Needs a disposable headless Wayland session and wtype; replaces its clipboard"]
    fn a_wayland_session_takes_every_format_after_real_input() {
        use std::{process::Command, rc::Rc, time::Instant};
        gtk::init().unwrap();
        let context = gtk::glib::MainContext::default();
        let run = |limit: Duration, done: &dyn Fn() -> bool| {
            let end = Instant::now() + limit;
            while !done() && Instant::now() < end {
                if !context.iteration(false) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            done()
        };
        let uris = ["file:///tmp/first%20file", "file:///tmp/second"].map(str::to_owned);
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        let pressed = Rc::new(std::cell::Cell::new(false));
        let seen = pressed.clone();
        let offered = uris.clone();
        window.connect_key_press_event(move |_, _| {
            assert!(publish(formats("cut", &offered), Held(1)));
            seen.set(true);
            gtk::glib::Propagation::Stop
        });
        window.show_all();
        run(Duration::from_millis(500), &|| false);

        // The other side of the clipboard, read while this side keeps answering.
        let paste = |arguments: Vec<String>| {
            let (sender, output) = mpsc::channel();
            std::thread::spawn(move || {
                let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
                sender.send(read_wl_paste(&arguments)).unwrap();
            });
            let mut answer = None;
            let end = Instant::now() + Duration::from_secs(5);
            while answer.is_none() && Instant::now() < end {
                context.iteration(false);
                answer = output.recv_timeout(Duration::from_millis(5)).ok();
            }
            answer.unwrap().unwrap()
        };
        // Without input the desktop refuses, and only a look at the clipboard tells.
        publish(formats("copy", &uris), Held(0));
        run(Duration::from_millis(200), &|| false);
        let types = paste(vec!["--list-types".into()]).unwrap_or_default();
        assert!(!types.contains(GNOME_FILES), "{types}");

        // The pauses let the window notice the keyboard that wtype brings along.
        let mut typing = Command::new("wtype")
            .args(["-s", "300", "-k", "x", "-s", "300"])
            .spawn()
            .unwrap();
        assert!(run(Duration::from_secs(5), &|| pressed.get()));
        assert!(typing.wait().unwrap().success());
        run(Duration::from_millis(200), &|| false);
        let types = paste(vec!["--list-types".into()]).unwrap();
        for (name, content) in formats("cut", &uris) {
            assert!(types.lines().any(|line| line == name), "{name}: {types}");
            let read = paste(vec!["--no-newline".into(), "--type".into(), name.clone()]);
            assert_eq!(read.as_deref(), Some(content.as_str()), "{name}");
        }
    }

    #[test]
    fn an_offer_that_was_replaced_is_not_handed_over() {
        let offer = |id| Current {
            id,
            action: "copy",
            uris: Vec::new(),
        };
        *current() = Some(offer(u64::MAX));
        drop(Held(u64::MAX - 1));
        assert!(current().is_some(), "an older offer ends later");
        drop(Held(u64::MAX));
        assert!(current().is_none());
    }
}

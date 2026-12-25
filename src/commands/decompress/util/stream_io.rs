use super::ExtractBudget;
use crate::runtime_lifecycle;
use serde::Serialize;
#[cfg(test)]
use std::cell::RefCell;
use std::{
    io::{self, Read, Write},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

const EXTRACT_CANCEL_CHECK_INTERVAL_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB

#[cfg(test)]
thread_local! {
    static COPY_CANCEL_AFTER_WRITES_FOR_TESTS: RefCell<Option<(usize, usize)>> = const { RefCell::new(None) };
}

#[derive(Serialize, Clone)]
struct ExtractProgressPayload {
    bytes: u64,
    total: u64,
    finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
}

#[derive(Clone)]
pub(crate) struct ProgressEmitter {
    app: tauri::AppHandle,
    event: String,
    total: u64,
    done: Arc<AtomicU64>,
    last_emit: Arc<AtomicU64>,
    last_emit_time_ms: Arc<AtomicU64>,
    /// The window shows that an archive is being read, not yet that it is extracted.
    reading: Arc<AtomicBool>,
}

impl ProgressEmitter {
    pub(crate) fn new(app: tauri::AppHandle, event: String, total: u64) -> Self {
        Self {
            app,
            event,
            total,
            done: Arc::new(AtomicU64::new(0)),
            last_emit: Arc::new(AtomicU64::new(0)),
            last_emit_time_ms: Arc::new(AtomicU64::new(0)),
            reading: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Tells how much of a compressed archive has been read before anything is extracted.
    pub(crate) fn reading(&self, read: u64, size: u64) {
        let now_ms = current_millis();
        let last_time = self.last_emit_time_ms.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last_time) < 1000 {
            return;
        }
        self.last_emit_time_ms.store(now_ms, Ordering::Relaxed);
        self.reading.store(true, Ordering::Relaxed);
        let bytes = self.done.load(Ordering::Relaxed);
        let _ = runtime_lifecycle::emit_if_running(
            &self.app,
            &self.event,
            ExtractProgressPayload {
                bytes,
                // Without a total, the bar does not claim that nothing happens yet.
                total: if bytes == 0 { 0 } else { self.total },
                finished: false,
                phase: Some(reading_phase(read, size)),
            },
        );
    }

    pub(crate) fn add(&self, delta: u64) {
        let done = self
            .done
            .fetch_add(delta, Ordering::Relaxed)
            .saturating_add(delta);
        let last = self.last_emit.load(Ordering::Relaxed);
        let now_ms = current_millis();
        let last_time = self.last_emit_time_ms.load(Ordering::Relaxed);
        if done != last
            && now_ms.saturating_sub(last_time) >= 1000
            && self
                .last_emit
                .compare_exchange(last, done, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            let _ = self.last_emit_time_ms.compare_exchange(
                last_time,
                now_ms,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            let _ = runtime_lifecycle::emit_if_running(
                &self.app,
                &self.event,
                ExtractProgressPayload {
                    bytes: done,
                    total: self.total,
                    finished: false,
                    phase: self
                        .reading
                        .swap(false, Ordering::Relaxed)
                        .then(|| "Extracting…".to_owned()),
                },
            );
        }
    }

    pub(crate) fn finish(&self) {
        let done = self.done.load(Ordering::Relaxed);
        self.last_emit.store(done, Ordering::Relaxed);
        self.last_emit_time_ms
            .store(current_millis(), Ordering::Relaxed);
        let _ = runtime_lifecycle::emit_if_running(
            &self.app,
            &self.event,
            ExtractProgressPayload {
                bytes: done,
                total: self.total,
                finished: true,
                phase: None,
            },
        );
    }
}

fn reading_phase(read: u64, size: u64) -> String {
    let percent = u128::from(read) * 100 / u128::from(size.max(1));
    format!("Reading archive… {}%", percent.min(100))
}

pub(crate) fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false)
}

pub(crate) fn check_cancel(cancel: Option<&AtomicBool>) -> io::Result<()> {
    if is_cancelled(cancel) {
        Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
    } else {
        Ok(())
    }
}

pub(crate) fn map_copy_err(context: &str, err: io::Error) -> String {
    if err.kind() == io::ErrorKind::Interrupted {
        "Extraction cancelled".into()
    } else {
        format!("{context}: {err}")
    }
}

pub(crate) fn map_io(action: &'static str) -> impl FnOnce(io::Error) -> String {
    move |e| format!("Failed to {action}: {e}")
}

pub(crate) fn copy_with_progress<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    progress: Option<&ProgressEmitter>,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
    buf: &mut [u8],
) -> io::Result<u64> {
    let mut written: u64 = 0;
    let mut since_cancel_check = EXTRACT_CANCEL_CHECK_INTERVAL_BYTES;
    loop {
        if since_cancel_check >= EXTRACT_CANCEL_CHECK_INTERVAL_BYTES {
            check_cancel(cancel)?;
            since_cancel_check = 0;
        }
        let n = reader.read(buf)?;
        if n == 0 {
            break;
        }
        budget.reserve_bytes(n as u64)?;
        writer.write_all(&buf[..n])?;
        #[cfg(test)]
        maybe_trigger_test_cancel(cancel);
        since_cancel_check = since_cancel_check.saturating_add(n as u64);
        written = written.saturating_add(n as u64);
        if let Some(p) = progress {
            p.add(n as u64);
        }
    }
    // BufWriter::drop discards flush errors. Success must mean that buffered
    // output reached the underlying writer, not merely its memory buffer.
    check_cancel(cancel)?;
    writer.flush()?;
    Ok(written)
}

pub(crate) fn current_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn set_copy_cancel_after_writes_for_tests(limit: Option<usize>) {
    COPY_CANCEL_AFTER_WRITES_FOR_TESTS.with(|state| {
        *state.borrow_mut() = limit.map(|threshold| (threshold, 0));
    });
}

#[cfg(test)]
fn maybe_trigger_test_cancel(cancel: Option<&AtomicBool>) {
    let Some(cancel) = cancel else {
        return;
    };
    COPY_CANCEL_AFTER_WRITES_FOR_TESTS.with(|state| {
        let mut state = state.borrow_mut();
        if let Some((threshold, writes)) = state.as_mut() {
            *writes = writes.saturating_add(1);
            if *writes >= *threshold {
                cancel.store(true, Ordering::Relaxed);
            }
        }
    });
}

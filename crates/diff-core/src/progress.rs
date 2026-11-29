use std::fmt;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Thread-safe progress sink used by the engine and security scanner.
///
/// The handle is intentionally lightweight and writes only to stderr. When
/// disabled, every method is a no-op, so library callers pay no formatting
/// cost and reports are unaffected.
#[derive(Clone)]
pub struct ProgressHandle {
    inner: Arc<Inner>,
}

struct Inner {
    enabled: AtomicBool,
    label: Mutex<String>,
    total: AtomicUsize,
    current: AtomicUsize,
    file_mode: AtomicBool,
    file_total: AtomicU64,
    file_current: AtomicU64,
    root_label: Mutex<String>,
    root_total: AtomicU64,
    root_current: AtomicU64,
    root_active: AtomicBool,
    entry_active: AtomicBool,
    entry_generation: AtomicU64,
    entry_owner: Mutex<Option<thread::ThreadId>>,
    entry_label: Mutex<String>,
    entry_total: AtomicU64,
    entry_current: AtomicU64,
    last_render: Mutex<Instant>,
    render_lock: Mutex<()>,
    spinner: AtomicUsize,
    drawn_lines: AtomicUsize,
    ticker: Mutex<Option<Ticker>>,
    #[cfg(test)]
    ticker_starts: AtomicUsize,
}

struct Ticker {
    stop: Arc<AtomicBool>,
    join: JoinHandle<()>,
}

impl fmt::Debug for ProgressHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProgressHandle")
            .field("enabled", &self.enabled())
            .field("current", &self.current())
            .field("total", &self.total())
            .finish()
    }
}

impl ProgressHandle {
    pub fn new(enabled: bool) -> Self {
        Self {
            inner: Arc::new(Inner {
                enabled: AtomicBool::new(enabled),
                label: Mutex::new(String::new()),
                total: AtomicUsize::new(0),
                current: AtomicUsize::new(0),
                file_mode: AtomicBool::new(false),
                file_total: AtomicU64::new(0),
                file_current: AtomicU64::new(0),
                root_label: Mutex::new(String::new()),
                root_total: AtomicU64::new(0),
                root_current: AtomicU64::new(0),
                root_active: AtomicBool::new(false),
                entry_active: AtomicBool::new(false),
                entry_generation: AtomicU64::new(0),
                entry_owner: Mutex::new(None),
                entry_label: Mutex::new(String::new()),
                entry_total: AtomicU64::new(0),
                entry_current: AtomicU64::new(0),
                last_render: Mutex::new(Instant::now() - Duration::from_secs(1)),
                render_lock: Mutex::new(()),
                spinner: AtomicUsize::new(0),
                drawn_lines: AtomicUsize::new(0),
                ticker: Mutex::new(None),
                #[cfg(test)]
                ticker_starts: AtomicUsize::new(0),
            }),
        }
    }

    pub fn auto() -> Self {
        Self::new(std::io::stderr().is_terminal())
    }

    pub fn disabled() -> Self {
        Self::new(false)
    }

    pub fn enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Relaxed)
    }

    pub fn current(&self) -> usize {
        self.inner.current.load(Ordering::Relaxed)
    }

    pub fn total(&self) -> usize {
        self.inner.total.load(Ordering::Relaxed)
    }

    pub fn start(&self, label: &str) {
        if !self.enabled() {
            return;
        }
        self.stop_ticker();
        self.inner.file_mode.store(false, Ordering::Relaxed);
        self.inner.root_active.store(false, Ordering::Relaxed);
        self.inner.root_total.store(0, Ordering::Relaxed);
        self.inner.root_current.store(0, Ordering::Relaxed);
        self.invalidate_entry();
        self.set_message(label);
        render(self, true);
    }

    /// Start a byte-oriented progress bar for one large file. A background
    /// ticker keeps the spinner moving while a parser is doing CPU work that
    /// does not report intermediate byte progress.
    pub fn start_file_analysis(&self, label: &str, total_bytes: u64) {
        if !self.enabled() {
            return;
        }
        self.stop_ticker();
        self.inner.total.store(0, Ordering::Relaxed);
        self.inner.current.store(0, Ordering::Relaxed);
        self.inner.file_total.store(total_bytes, Ordering::Relaxed);
        self.inner.file_current.store(0, Ordering::Relaxed);
        self.inner.file_mode.store(true, Ordering::Relaxed);
        self.inner.root_total.store(total_bytes, Ordering::Relaxed);
        self.inner.root_current.store(0, Ordering::Relaxed);
        self.inner.root_active.store(true, Ordering::Relaxed);
        if let Ok(mut current) = self.inner.label.lock() {
            *current = label.to_string();
        }
        if let Ok(mut current) = self.inner.root_label.lock() {
            *current = label.to_string();
        }
        render(self, true);
        self.start_ticker();
    }

    pub fn set_file_bytes(&self, current: u64) {
        if !self.enabled() {
            return;
        }
        self.inner.file_current.store(current, Ordering::Relaxed);
        self.inner.root_current.store(current, Ordering::Relaxed);
    }

    pub fn add_file_bytes(&self, delta: u64) {
        if !self.enabled() || delta == 0 {
            return;
        }
        self.inner.file_current.fetch_add(delta, Ordering::Relaxed);
        self.inner.root_current.fetch_add(delta, Ordering::Relaxed);
    }

    /// Claim the shared per-entry bar. Returns `None` when another worker is
    /// already showing an entry or progress is disabled. The returned guard
    /// clears the slot on drop.
    ///
    /// A worker may replace its own outer bar with a nested archive's entry,
    /// but a different worker must not steal the single shared bar: competing
    /// byte counters and labels otherwise make the bar jump or appear stuck.
    pub fn try_start_entry(&self, label: &str, total_bytes: u64) -> Option<EntryProgress> {
        if !self.enabled() {
            return None;
        }
        let current_thread = thread::current().id();
        {
            let Ok(mut owner) = self.inner.entry_owner.lock() else {
                return None;
            };
            if owner.is_some_and(|owner| owner != current_thread) {
                return None;
            }
            *owner = Some(current_thread);
        }
        // Nested archives replace the outer entry bar while they are being
        // expanded. The generation makes an older guard's Drop harmless.
        let generation = self.inner.entry_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner.entry_active.store(true, Ordering::Relaxed);
        self.inner.entry_total.store(total_bytes, Ordering::Relaxed);
        self.inner.entry_current.store(0, Ordering::Relaxed);
        if let Ok(mut current) = self.inner.entry_label.lock() {
            *current = label.to_string();
        }
        render(self, false);
        self.start_ticker();
        Some(EntryProgress {
            handle: self.clone(),
            generation,
        })
    }

    pub fn add_entry_bytes(&self, delta: u64) {
        if !self.enabled() || delta == 0 {
            return;
        }
        self.inner.entry_current.fetch_add(delta, Ordering::Relaxed);
    }

    fn finish_entry(&self, generation: u64) {
        if !self.enabled() {
            return;
        }
        let Ok(mut owner) = self.inner.entry_owner.lock() else {
            return;
        };
        if self.inner.entry_generation.load(Ordering::Relaxed) != generation {
            return;
        }
        self.inner.entry_active.store(false, Ordering::Relaxed);
        *owner = None;
        drop(owner);
        render(self, false);
    }

    /// Invalidate any live entry guard (for example when a comparison ends)
    /// and release the entry-bar owner.
    fn invalidate_entry(&self) {
        let Ok(mut owner) = self.inner.entry_owner.lock() else {
            return;
        };
        self.inner.entry_generation.fetch_add(1, Ordering::Relaxed);
        self.inner.entry_active.store(false, Ordering::Relaxed);
        *owner = None;
    }

    fn start_ticker(&self) {
        // Creation is atomic with respect to the slot: two workers entering
        // the same archive at once must not detach one ticker by overwriting
        // the other's handle, which would leave a thread rendering forever.
        let Ok(mut slot) = self.inner.ticker.lock() else {
            return;
        };
        if slot.is_some() {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let join = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(100));
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                render_inner(&inner, false);
            }
        });
        #[cfg(test)]
        self.inner.ticker_starts.fetch_add(1, Ordering::Relaxed);
        *slot = Some(Ticker { stop, join });
    }

    fn stop_ticker(&self) {
        let ticker = self
            .inner
            .ticker
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(ticker) = ticker {
            ticker.stop.store(true, Ordering::Relaxed);
            let _ = ticker.join.join();
        }
    }

    pub fn set_message(&self, label: &str) {
        if !self.enabled() {
            return;
        }
        if let Ok(mut current) = self.inner.label.lock() {
            *current = label.to_string();
        }
        render(self, false);
    }

    pub fn add_total(&self, count: usize) {
        if self.enabled() && count > 0 {
            let was_file = self.inner.file_mode.swap(false, Ordering::Relaxed);
            // Keep the ticker alive while a top-level file is still being
            // analysed; the root bar stays visible next to entry progress.
            if was_file && !self.inner.root_active.load(Ordering::Relaxed) {
                self.stop_ticker();
            }
            let previous = self.inner.total.fetch_add(count, Ordering::Relaxed);
            if previous == 0 {
                render(self, true);
            }
        }
    }

    pub fn inc(&self, label: &str) {
        if !self.enabled() {
            return;
        }
        self.inner.current.fetch_add(1, Ordering::Relaxed);
        self.set_message(label);
    }

    pub fn finish(&self) {
        if !self.enabled() {
            return;
        }
        self.stop_ticker();
        self.inner.file_mode.store(false, Ordering::Relaxed);
        self.inner.file_total.store(0, Ordering::Relaxed);
        self.inner.file_current.store(0, Ordering::Relaxed);
        self.inner.root_active.store(false, Ordering::Relaxed);
        self.inner.root_total.store(0, Ordering::Relaxed);
        self.inner.root_current.store(0, Ordering::Relaxed);
        self.invalidate_entry();
        self.inner.entry_total.store(0, Ordering::Relaxed);
        self.inner.entry_current.store(0, Ordering::Relaxed);
        clear_progress_lines(&self.inner);
    }

    /// Clear counters and the label before a new phase (for example downloads
    /// followed by comparison). The handle stays enabled.
    pub fn reset(&self) {
        if !self.enabled() {
            return;
        }
        self.stop_ticker();
        self.inner.file_mode.store(false, Ordering::Relaxed);
        self.inner.file_total.store(0, Ordering::Relaxed);
        self.inner.file_current.store(0, Ordering::Relaxed);
        self.inner.root_active.store(false, Ordering::Relaxed);
        self.inner.root_total.store(0, Ordering::Relaxed);
        self.inner.root_current.store(0, Ordering::Relaxed);
        self.invalidate_entry();
        self.inner.entry_total.store(0, Ordering::Relaxed);
        self.inner.entry_current.store(0, Ordering::Relaxed);
        self.inner.total.store(0, Ordering::Relaxed);
        self.inner.current.store(0, Ordering::Relaxed);
        if let Ok(mut label) = self.inner.label.lock() {
            label.clear();
        }
    }
}

pub struct EntryProgress {
    handle: ProgressHandle,
    generation: u64,
}

impl EntryProgress {
    pub fn handle(&self) -> &ProgressHandle {
        &self.handle
    }
}

impl Drop for EntryProgress {
    fn drop(&mut self) {
        self.handle.finish_entry(self.generation);
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn render(handle: &ProgressHandle, force: bool) {
    render_inner(&handle.inner, force);
}

fn render_inner(inner: &Inner, force: bool) {
    if !inner.enabled.load(Ordering::Relaxed) {
        return;
    }
    // Serialize whole frames. The throttle and the `drawn_lines` cursor state
    // are only coherent when a frame is formatted and written as one unit;
    // otherwise a ticker and a worker can both satisfy the throttle and
    // interleave cursor movement.
    let Ok(_render) = inner.render_lock.lock() else {
        return;
    };
    let now = Instant::now();
    {
        let Ok(mut last) = inner.last_render.lock() else {
            return;
        };
        if !force && now.duration_since(*last) < Duration::from_millis(80) {
            return;
        }
        *last = now;
    }
    let label = inner
        .label
        .lock()
        .map(|label| label.chars().take(40).collect::<String>())
        .unwrap_or_default();
    let root_label = inner
        .root_label
        .lock()
        .map(|label| label.chars().take(18).collect::<String>())
        .unwrap_or_default();
    let spinner = ["|", "/", "-", "\\"][inner.spinner.fetch_add(1, Ordering::Relaxed) % 4];
    let entry_active = inner.entry_active.load(Ordering::Relaxed);
    let root_active = inner.root_active.load(Ordering::Relaxed);
    let count_total = inner.total.load(Ordering::Relaxed);
    let count_current = inner.current.load(Ordering::Relaxed).min(count_total);
    let entry_total = inner.entry_total.load(Ordering::Relaxed);
    let entry_current = inner.entry_current.load(Ordering::Relaxed).min(entry_total);
    let entry_label = inner
        .entry_label
        .lock()
        .map(|label| label.chars().take(24).collect::<String>())
        .unwrap_or_default();

    let entries_bar = if count_total > 0 {
        let (bar, percent) = progress_bar(count_current as u64, count_total as u64, 10);
        format!("entries {bar} {count_current}/{count_total} {percent:>3}%")
    } else {
        String::new()
    };
    let root_bar = if root_active && inner.root_total.load(Ordering::Relaxed) > 0 {
        let total = inner.root_total.load(Ordering::Relaxed);
        let current = inner.root_current.load(Ordering::Relaxed).min(total);
        let (bar, percent) = progress_bar(current, total, 10);
        Some(format!("{root_label} {bar} {percent:>3}%"))
    } else {
        None
    };

    let overall = if count_total > 0 {
        match root_bar {
            Some(root) => format!("{spinner} {root} | {entries_bar}"),
            None => format!("{spinner} {label:<40} {entries_bar}"),
        }
    } else if inner.file_mode.load(Ordering::Relaxed) {
        let total = inner.file_total.load(Ordering::Relaxed);
        let current = inner.file_current.load(Ordering::Relaxed).min(total);
        if total > 0 {
            let (bar, percent) = progress_bar(current, total, 20);
            format!(
                "{spinner} {label:<40} {bar} {}/{} {percent:>3}%",
                format_bytes(current),
                format_bytes(total)
            )
        } else {
            format!("{spinner} {label}")
        }
    } else if entry_active {
        // No archive counter yet; show the active entry on the first line.
        entry_line(
            spinner,
            entry_label.as_str(),
            entry_current,
            entry_total,
            true,
        )
    } else {
        format!("{spinner} {label}")
    };

    let entry = if entry_active {
        Some(entry_line(
            spinner,
            entry_label.as_str(),
            entry_current,
            entry_total,
            false,
        ))
    } else {
        None
    };

    let terminal = std::io::stderr().is_terminal();
    let two_lines = terminal && count_total > 0 && (entry.is_some() || root_active);
    let lines = if two_lines {
        vec![
            overall,
            entry.unwrap_or_else(|| {
                if label.is_empty() {
                    format!("{spinner} preparing next entry")
                } else {
                    format!("{spinner} {label}")
                }
            }),
        ]
    } else {
        vec![overall]
    };
    draw_progress_lines(inner, &lines, terminal);
}

fn progress_bar(current: u64, total: u64, width: usize) -> (String, usize) {
    if total == 0 {
        return ("[]".to_string(), 0);
    }
    let filled = ((current as u128 * width as u128) / total as u128) as usize;
    let percent = ((current as u128 * 100) / total as u128) as usize;
    (
        format!("[{}{}]", "#".repeat(filled), "-".repeat(width - filled)),
        percent,
    )
}

fn entry_line(
    spinner: &str,
    label: &str,
    current: u64,
    total: u64,
    include_spinner: bool,
) -> String {
    let prefix = if include_spinner {
        format!("{spinner} ")
    } else {
        String::new()
    };
    if total > 0 {
        let (bar, percent) = progress_bar(current, total, 12);
        let suffix = if current >= total { " (analyzing)" } else { "" };
        format!(
            "{prefix}{label:<24} {bar} {}/{} {percent:>3}%{suffix}",
            format_bytes(current),
            format_bytes(total)
        )
    } else {
        format!("{prefix}{label}")
    }
}

fn draw_progress_lines(inner: &Inner, lines: &[String], terminal: bool) {
    let mut stderr = std::io::stderr().lock();
    // Read the cursor state only after taking the output lock. Another frame
    // may have advanced it between the caller's formatting and this point.
    let drawn = inner.drawn_lines.load(Ordering::Relaxed);
    if !terminal {
        let joined = lines.join(" | ");
        let joined: String = joined.chars().take(100).collect();
        let _ = write!(stderr, "\r{joined:<100}");
        let _ = stderr.flush();
        return;
    }
    if drawn > 0 {
        let _ = write!(stderr, "\r");
        for _ in 1..drawn {
            let _ = write!(stderr, "\x1b[1A");
        }
    }
    let count = drawn.max(lines.len());
    for index in 0..count {
        let _ = write!(stderr, "\x1b[2K");
        if let Some(line) = lines.get(index) {
            let line: String = line.chars().take(100).collect();
            let _ = write!(stderr, "{line:<100}");
        }
        if index + 1 < count {
            let _ = writeln!(stderr);
        }
    }
    if drawn > lines.len() {
        for _ in 0..(drawn - lines.len()) {
            let _ = write!(stderr, "\x1b[1A");
        }
    }
    inner.drawn_lines.store(lines.len(), Ordering::Relaxed);
    let _ = stderr.flush();
}

#[cfg(test)]
#[path = "../tests/unit/progress.rs"]
mod tests;

fn clear_progress_lines(inner: &Inner) {
    let Ok(_render) = inner.render_lock.lock() else {
        return;
    };
    let drawn = inner.drawn_lines.swap(0, Ordering::Relaxed);
    let terminal = std::io::stderr().is_terminal();
    let mut stderr = std::io::stderr().lock();
    if !terminal {
        let _ = write!(stderr, "\r{}\r", " ".repeat(100));
        let _ = stderr.flush();
        return;
    }
    if drawn > 0 {
        let _ = write!(stderr, "\r");
        for _ in 1..drawn {
            let _ = write!(stderr, "\x1b[1A");
        }
        for index in 0..drawn {
            let _ = write!(stderr, "\x1b[2K");
            if index + 1 < drawn {
                let _ = writeln!(stderr);
            }
        }
        for _ in 0..drawn.saturating_sub(1) {
            let _ = write!(stderr, "\x1b[1A");
        }
        let _ = write!(stderr, "\r");
    }
    let _ = stderr.flush();
}

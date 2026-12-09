use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

pub const DEFAULT_MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug)]
struct RotatingFileState {
    log_path: PathBuf,
    backup_path: PathBuf,
    max_bytes: u64,
    current_bytes: u64,
    file: Option<File>,
}

impl RotatingFileState {
    fn open(log_path: PathBuf, max_bytes: u64) -> io::Result<Self> {
        if let Some(parent) = log_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let backup_path = PathBuf::from(format!("{}.1", log_path.display()));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        let current_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);

        Ok(Self {
            log_path,
            backup_path,
            max_bytes: max_bytes.max(1),
            current_bytes,
            file: Some(file),
        })
    }

    fn rotate(&mut self) -> io::Result<()> {
        // Close the active file handle first so Windows permits renaming `clutchbox.log`.
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        if self.backup_path.exists() {
            let _ = fs::remove_file(&self.backup_path);
        }
        if self.log_path.exists() {
            if let Err(_rename_err) = fs::rename(&self.log_path, &self.backup_path) {
                // If another reader prevents renaming, truncate the active file instead of growing unboundedly.
                let truncated = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&self.log_path)?;
                self.file = Some(truncated);
                self.current_bytes = 0;
                return Ok(());
            }
        }
        let fresh = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.log_path)?;
        self.file = Some(fresh);
        self.current_bytes = 0;
        Ok(())
    }

    fn write_bytes(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.current_bytes > 0
            && self.current_bytes.saturating_add(buf.len() as u64) > self.max_bytes
        {
            self.rotate()?;
        }

        if self.file.is_none() {
            self.file = Some(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.log_path)?,
            );
        }

        let written = if let Some(ref mut file) = self.file {
            file.write_all(buf)?;
            buf.len()
        } else {
            0
        };
        self.current_bytes = self.current_bytes.saturating_add(written as u64);
        Ok(written)
    }

    fn flush_file(&mut self) -> io::Result<()> {
        if let Some(ref mut file) = self.file {
            file.flush()?;
        }
        Ok(())
    }
}

/// Thread-safe rotating file writer targeting `<logs_dir>/clutchbox.log` with a single `.1` backup.
#[derive(Debug, Clone)]
pub struct RotatingLogWriter {
    inner: Arc<Mutex<RotatingFileState>>,
}

impl RotatingLogWriter {
    pub fn new(log_path: impl Into<PathBuf>, max_bytes: u64) -> io::Result<Self> {
        let state = RotatingFileState::open(log_path.into(), max_bytes)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(state)),
        })
    }
}

impl Write for RotatingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.flush_file()
    }
}

impl<'a> MakeWriter<'a> for RotatingLogWriter {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// `tracing_subscriber` writer that always logs to the rotating log file and optionally mirrors to `stderr`.
#[derive(Debug, Clone)]
pub struct DaemonMakeWriter {
    file: Option<RotatingLogWriter>,
    mirror_stderr: bool,
}

impl DaemonMakeWriter {
    pub fn new(file: Option<RotatingLogWriter>, mirror_stderr: bool) -> Self {
        Self {
            file,
            mirror_stderr,
        }
    }
}

pub struct DaemonLogSink {
    file: Option<RotatingLogWriter>,
    mirror_stderr: bool,
}

impl Write for DaemonLogSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(ref mut file) = self.file {
            let _ = file.write_all(buf);
        }
        if self.mirror_stderr {
            let _ = io::stderr().write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(ref mut file) = self.file {
            let _ = file.flush();
        }
        if self.mirror_stderr {
            let _ = io::stderr().flush();
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for DaemonMakeWriter {
    type Writer = DaemonLogSink;

    fn make_writer(&'a self) -> Self::Writer {
        DaemonLogSink {
            file: self.file.clone(),
            mirror_stderr: self.mirror_stderr,
        }
    }
}

/// Detaches the attached Windows console window so background tray mode runs silently.
pub fn detach_console_if_windows() {
    #[cfg(windows)]
    {
        unsafe {
            let _ = windows::Win32::System::Console::FreeConsole();
        }
    }
}

/// Initializes file-backed (and optional stderr-mirrored) tracing logging under `logs_dir/clutchbox.log`.
#[allow(dead_code)]
pub fn init_logging(logs_dir: &Path, mirror_stderr: bool) -> PathBuf {
    init_logging_with_level(logs_dir, mirror_stderr, "info")
}

/// Initializes logging with an explicit default filter level (overridden by `RUST_LOG` if set).
pub fn init_logging_with_level(
    logs_dir: &Path,
    mirror_stderr: bool,
    default_level: &str,
) -> PathBuf {
    let log_path = logs_dir.join("clutchbox.log");
    let file_writer = RotatingLogWriter::new(&log_path, DEFAULT_MAX_LOG_BYTES).ok();
    let make_writer = DaemonMakeWriter::new(file_writer, mirror_stderr);
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));

    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(filter)
        .with_writer(make_writer)
        .try_init();

    log_path
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!("clutchbox_{label}_{}_{}", std::process::id(), nanos))
    }

    #[test]
    fn rotating_log_writer_rotates_and_preserves_new_writes() {
        let dir = unique_temp_dir("log_rotate");
        let log_path = dir.join("clutchbox.log");
        let backup_path = dir.join("clutchbox.log.1");

        let mut writer = RotatingLogWriter::new(&log_path, 80).expect("create rotating log writer");
        let first_chunk = b"0123456789abcdef0123456789abcdef0123456789abcdef\n"; // 49 bytes
        let second_chunk = b"second-line-exceeds-limit-and-triggers-rotation\n"; // 48 bytes
        let third_chunk = b"newest-preserved-line\n";

        writer.write_all(first_chunk).expect("write first chunk");
        assert!(log_path.exists());
        assert!(!backup_path.exists());

        writer.write_all(second_chunk).expect("write second chunk");
        writer.write_all(third_chunk).expect("write third chunk");
        writer.flush().expect("flush");

        assert!(backup_path.exists(), "expected rotated clutchbox.log.1");
        let backup_contents = fs::read_to_string(&backup_path).expect("read backup");
        let active_contents = fs::read_to_string(&log_path).expect("read active log");

        assert_eq!(backup_contents.as_bytes(), first_chunk);
        assert!(active_contents.contains("second-line-exceeds-limit-and-triggers-rotation"));
        assert!(active_contents.contains("newest-preserved-line"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_falls_back_to_truncate_when_rename_fails() {
        let dir = unique_temp_dir("log_rotate_fallback");
        let log_path = dir.join("clutchbox.log");
        let backup_path = dir.join("clutchbox.log.1");
        fs::create_dir_all(&backup_path).expect("create blocking dir");
        fs::write(backup_path.join("lock.txt"), b"busy").expect("populate blocking dir");

        let mut writer = RotatingLogWriter::new(&log_path, 40).expect("create rotating log writer");
        writer
            .write_all(b"0123456789abcdef0123456789abcdef\n")
            .expect("first write");
        writer
            .write_all(b"truncated-fresh-line\n")
            .expect("second write falls back to truncate");
        writer.flush().expect("flush");

        let active_contents = fs::read_to_string(&log_path).expect("read active log");
        assert_eq!(active_contents, "truncated-fresh-line\n");

        let _ = fs::remove_dir_all(&dir);
    }
}

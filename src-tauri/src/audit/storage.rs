use chrono::NaiveDate;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const LIMIT: u64 = 100 * 1024 * 1024;
const PART: u64 = 5 * 1024 * 1024;

pub(super) struct Store {
    dir: PathBuf,
    limit: u64,
    part: u64,
}

fn append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    // Windows LockFileEx requires read or write access, append-only is insufficient.
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

struct Segment {
    date: NaiveDate,
    name: String,
    size: u64,
    modified: std::time::SystemTime,
}

fn parse_name(name: &str) -> Option<NaiveDate> {
    let stem = name.strip_suffix(".log")?;
    let stem = stem
        .strip_prefix("crosslink-")
        .or_else(|| stem.strip_prefix("crash-"))?;
    let (day, index) = stem.rsplit_once('-')?;
    if day.len() != 10 || index.len() != 6 || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            limit: LIMIT,
            part: PART,
        }
    }

    #[cfg(test)]
    pub fn with_limits(mut self, part: u64, limit: u64) -> Self {
        self.part = part;
        self.limit = limit;
        self
    }

    fn lock(&self) -> io::Result<File> {
        fs::create_dir_all(&self.dir)?;
        let lock = append(&self.dir.join(".writer.lock"))?;
        for _ in 0..10 {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        Err(io::ErrorKind::WouldBlock.into())
    }

    // Each live process holds its own lock. A second launch must never be
    // mistaken for an interrupted run, even when Windows reuses a process id.
    pub fn mark(&self, run: Uuid) -> io::Result<(File, Vec<Uuid>)> {
        let _guard = self.lock()?;
        let file = append(&self.marker(run))?;
        file.try_lock().map_err(io::Error::from)?;
        let mut interrupted = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".running"))
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            if id == run || entry.path() != self.marker(id) {
                continue;
            }
            let previous = append(&entry.path())?;
            if previous.try_lock().is_ok() {
                drop(previous);
                fs::remove_file(entry.path())?;
                interrupted.push(id);
            }
        }
        Ok((file, interrupted))
    }

    fn marker(&self, run: Uuid) -> PathBuf {
        self.dir.join(format!("{run}.running"))
    }

    pub fn finish(&self, run: Uuid, marker: File) -> io::Result<()> {
        let _guard = self.lock()?;
        drop(marker);
        fs::remove_file(self.marker(run))
    }

    fn inventory(&self, day: NaiveDate) -> io::Result<Vec<Segment>> {
        let mut segments = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(date) = parse_name(&name) else {
                continue;
            };
            if !entry.file_type()?.is_file() {
                continue;
            }
            if (day - date).num_days() >= 7 {
                fs::remove_file(entry.path())?;
                continue;
            }
            let meta = entry.metadata()?;
            segments.push(Segment {
                date,
                name,
                size: meta.len(),
                modified: meta.modified()?,
            });
        }
        segments.sort_by_key(|s| (s.date, s.modified));
        Ok(segments)
    }

    pub fn write(&self, day: NaiveDate, crash: bool, bytes: &[u8]) -> io::Result<()> {
        let _guard = self.lock()?;
        if bytes.len() as u64 > self.limit {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let segments = self.inventory(day)?;
        let kind = if crash { "crash" } else { "crosslink" };
        let prefix = format!("{kind}-{day}-");
        let mut total = segments.iter().map(|s| s.size).sum::<u64>() + bytes.len() as u64;
        let mut index = 0;
        for segment in segments {
            if total > self.limit {
                fs::remove_file(self.dir.join(&segment.name))?;
                total -= segment.size;
            } else if let Some(suffix) = segment.name.strip_prefix(&prefix) {
                let current = suffix[..6].parse::<u64>().map_err(io::Error::other)?;
                let full = segment.size + bytes.len() as u64 > self.part;
                index = index.max(current + u64::from(full));
            }
        }
        let path = self.dir.join(format!("{prefix}{index:06}.log"));
        if path.is_symlink() || total > self.limit || index > 999999 {
            return Err(io::Error::other("unsafe or oversized log segment"));
        }
        append(&path)?.write_all(bytes)
    }
}

use crate::error::{Error, Result};
use crate::types::JobProgress;
use flate2::{write::GzEncoder, Compression};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A running backup / restore that the user can cancel.
#[derive(Default)]
pub struct Job(AtomicBool);

impl Job {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn check(&self) -> Result<()> {
        if self.0.load(Ordering::Relaxed) { Err(Error::Cancelled) } else { Ok(()) }
    }
}

enum Sink {
    Plain(File),
    Gzip(GzEncoder<File>),
}

/// Buffered writer for .sql / .sql.gz dump files. The file is deleted unless `finish` is called,
/// so a failed or cancelled backup never leaves half a file behind.
pub struct DumpWriter {
    path: PathBuf,
    sink: Option<Sink>,
    pending: Vec<u8>,
    /// Uncompressed bytes written so far.
    pub bytes: u64,
}

const FLUSH_AT: usize = 256 * 1024;

impl DumpWriter {
    pub fn create(path: &Path) -> Result<Self> {
        let file = File::create(path)?;
        let gzip = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gz"));
        let sink = if gzip { Sink::Gzip(GzEncoder::new(file, Compression::new(6))) } else { Sink::Plain(file) };
        Ok(DumpWriter { path: path.to_path_buf(), sink: Some(sink), pending: vec![], bytes: 0 })
    }

    pub fn write(&mut self, data: impl AsRef<[u8]>) -> Result<()> {
        self.pending.extend_from_slice(data.as_ref());
        if self.pending.len() >= FLUSH_AT { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<()> {
        match self.sink.as_mut() {
            Some(Sink::Plain(f)) => f.write_all(&self.pending)?,
            Some(Sink::Gzip(z)) => z.write_all(&self.pending)?,
            None => {}
        }
        self.bytes += self.pending.len() as u64;
        self.pending.clear();
        Ok(())
    }

    pub fn finish(mut self) -> Result<u64> {
        self.flush()?;
        // Left in place until everything reached the disk, so a full disk still cleans up.
        let done = match self.sink.as_mut() {
            Some(Sink::Plain(f)) => f.sync_all(),
            Some(Sink::Gzip(z)) => z.try_finish().and_then(|_| z.get_ref().sync_all()),
            None => Ok(()),
        };
        done?;
        self.sink = None;
        Ok(self.bytes)
    }
}

impl Drop for DumpWriter {
    fn drop(&mut self) {
        if self.sink.take().is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Passes on progress at most every 150 ms, plus the last one on `flush`.
pub struct Progress<'a> {
    send: &'a (dyn Fn(JobProgress) + Send + Sync),
    state: Mutex<(Option<Instant>, Option<JobProgress>)>,
}

impl<'a> Progress<'a> {
    pub fn new(send: &'a (dyn Fn(JobProgress) + Send + Sync)) -> Self {
        Progress { send, state: Mutex::new((None, None)) }
    }

    pub fn report(&self, p: JobProgress) {
        let mut s = self.state.lock().unwrap();
        if s.0.is_none_or(|t| t.elapsed() >= Duration::from_millis(150)) {
            *s = (Some(Instant::now()), None);
            (self.send)(p);
        } else {
            s.1 = Some(p);
        }
    }

    pub fn flush(&self) {
        if let Some(p) = self.state.lock().unwrap().1.take() {
            (self.send)(p);
        }
    }
}

/// What a dump contains: everything, structure only, or structure + the first N rows.
#[derive(Debug, Clone, Copy)]
pub struct DumpContents {
    pub include_data: bool,
    /// Rows per table when sampling; None = all rows.
    pub sample_rows: Option<u64>,
}

impl DumpContents {
    pub fn describe(&self) -> String {
        match (self.include_data, self.sample_rows) {
            (false, _) => "structure only".into(),
            (true, Some(n)) => format!("structure + sample data (up to {n} rows per table)"),
            (true, None) => "structure + data".into(),
        }
    }

    pub fn limit(&self) -> String {
        self.sample_rows.map(|n| format!(" LIMIT {n}")).unwrap_or_default()
    }
}

/// Orders items so each comes after the ones it depends on; cycles are cut where they are found.
pub fn dependency_order(count: usize, deps: impl Fn(usize) -> Vec<usize>) -> Vec<usize> {
    fn visit(i: usize, deps: &dyn Fn(usize) -> Vec<usize>, seen: &mut [bool], out: &mut Vec<usize>) {
        if std::mem::replace(&mut seen[i], true) {
            return;
        }
        for d in deps(i) {
            visit(d, deps, seen, out);
        }
        out.push(i);
    }
    let mut seen = vec![false; count];
    let mut out = vec![];
    for i in 0..count {
        visit(i, &deps, &mut seen, &mut out);
    }
    out
}

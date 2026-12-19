//! Line sources: files (with -f / -F semantics) and standard input.
//! Each source runs on its own OS thread and talks to the engine over a channel.

#![forbid(unsafe_code)]

use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use notify::{RecursiveMode, Watcher};
use parking_lot::{Condvar, Mutex};
use tokio::sync::mpsc;
use typed_builder::TypedBuilder;

use tailf_r_domain::{FileId, LinesSpec, LogLine};
use tailf_r_error::{strerror, TailError};

#[derive(Debug)]
pub enum SourceEvent {
    /// History used only to train the model, never printed.
    Train { file: FileId, lines: Vec<String> },
    Line { file: FileId, line: LogLine, live: bool },
    CaughtUp { file: FileId },
    Notice { file: FileId, message: String, error: bool },
    Eof { file: FileId },
}

pub type SourceTx = mpsc::Sender<SourceEvent>;

#[derive(Debug, Clone)]
pub enum SourceKind {
    Stdin,
    Path(PathBuf),
}

#[derive(Debug, Clone)]
pub struct SourceSpec {
    pub id: FileId,
    pub display: String,
    pub kind: SourceKind,
}

#[derive(Debug, Clone, TypedBuilder)]
pub struct FollowOptions {
    lines: LinesSpec,
    follow: bool,
    follow_name: bool,
    retry: bool,
    sleep: Duration,
    train_lines: usize,
}

/// Makes sources print their initial block one after another, in argument
/// order, the way tail does, while still following in parallel afterwards.
#[derive(Default)]
pub struct Turnstile {
    turn: Mutex<usize>,
    cv: Condvar,
}

impl Turnstile {
    fn wait_for(&self, ticket: usize) {
        let mut turn = self.turn.lock();
        while *turn < ticket {
            self.cv.wait(&mut turn);
        }
    }

    fn advance(&self) {
        *self.turn.lock() += 1;
        self.cv.notify_all();
    }
}

/// Advances the turnstile exactly once, whichever way the source exits.
struct TurnGuard(Arc<Turnstile>);

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.0.advance();
    }
}

pub fn spawn(
    spec: SourceSpec,
    opts: FollowOptions,
    turnstile: Arc<Turnstile>,
    tx: SourceTx,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("source-{}", spec.id.0))
        .spawn(move || {
            turnstile.wait_for(spec.id.0);
            let guard = TurnGuard(turnstile);
            let _ = match &spec.kind {
                SourceKind::Stdin => run_stdin(spec.id, &opts, guard, &tx),
                SourceKind::Path(p) => run_path(spec.id, p, &spec.display, &opts, guard, &tx),
            };
        })
        .expect("failed to spawn source thread")
}

fn send(tx: &SourceTx, ev: SourceEvent) -> Option<()> {
    tx.blocking_send(ev).ok()
}

fn notice(tx: &SourceTx, file: FileId, message: String, error: bool) -> Option<()> {
    send(tx, SourceEvent::Notice { file, message, error })
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\r').to_owned()
}

fn run_stdin(id: FileId, o: &FollowOptions, guard: TurnGuard, tx: &SourceTx) -> Option<()> {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut buf = Vec::new();

    if o.follow {
        send(tx, SourceEvent::CaughtUp { file: id })?;
        drop(guard);
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if buf.last() == Some(&b'\n') {
                        buf.pop();
                    }
                    let line = LogLine::from_bytes(std::mem::take(&mut buf));
                    send(tx, SourceEvent::Line { file: id, line, live: true })?;
                }
            }
        }
        return send(tx, SourceEvent::Eof { file: id });
    }

    match o.lines {
        LinesSpec::Last(n) => {
            let cap = n.max(o.train_lines).max(1);
            let mut ring: VecDeque<Vec<u8>> = VecDeque::with_capacity(cap.min(65_536));
            let mut trailing_nl = true;
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        trailing_nl = buf.last() == Some(&b'\n');
                        if trailing_nl {
                            buf.pop();
                        }
                        if ring.len() == cap {
                            ring.pop_front();
                        }
                        ring.push_back(std::mem::take(&mut buf));
                    }
                }
            }
            let lines: Vec<Vec<u8>> = ring.into();
            emit_window(id, lines, n, trailing_nl, tx)?;
        }
        LinesSpec::FromLine(k) => {
            let mut i = 0usize;
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        i += 1;
                        let complete = buf.last() == Some(&b'\n');
                        if complete {
                            buf.pop();
                        }
                        if i >= k {
                            let bytes = std::mem::take(&mut buf);
                            let line = if complete { LogLine::from_bytes(bytes) } else { LogLine::unterminated(bytes) };
                            send(tx, SourceEvent::Line { file: id, line, live: false })?;
                        }
                    }
                }
            }
        }
    }
    send(tx, SourceEvent::CaughtUp { file: id })?;
    drop(guard);
    send(tx, SourceEvent::Eof { file: id })
}

/// Send `lines`, of which only the last `n` are printed; the rest train the model.
fn emit_window(id: FileId, lines: Vec<Vec<u8>>, n: usize, trailing_nl: bool, tx: &SourceTx) -> Option<()> {
    let split = lines.len().saturating_sub(n);
    let mut lines = lines;
    let shown = lines.split_off(split);
    if !lines.is_empty() {
        send(tx, SourceEvent::Train { file: id, lines: lines.iter().map(|l| lossy(l)).collect() })?;
    }
    let last = shown.len().saturating_sub(1);
    for (i, l) in shown.into_iter().enumerate() {
        let line = if i == last && !trailing_nl { LogLine::unterminated(l) } else { LogLine::from_bytes(l) };
        send(tx, SourceEvent::Line { file: id, line, live: false })?;
    }
    Some(())
}

fn run_path(
    id: FileId,
    path: &Path,
    display: &str,
    o: &FollowOptions,
    guard: TurnGuard,
    tx: &SourceTx,
) -> Option<()> {
    let mut guard = Some(guard);
    let retry = o.retry || o.follow_name;

    let mut file = loop {
        match File::open(path) {
            Ok(f) => break f,
            Err(e) => {
                let err = TailError::Open { path: display.to_owned(), reason: strerror(&e) };
                if retry && o.follow {
                    notice(tx, id, format!("{err}; retrying"), true)?;
                    drop(guard.take());
                    while !path.exists() {
                        std::thread::sleep(o.sleep);
                        if tx.is_closed() {
                            return None;
                        }
                    }
                    notice(tx, id, format!("'{display}' has appeared;  following new file"), false)?;
                    continue;
                }
                notice(tx, id, err.to_string(), true)?;
                drop(guard.take());
                return send(tx, SourceEvent::Eof { file: id });
            }
        }
    };

    if file.metadata().map(|m| m.is_dir()).unwrap_or(false) {
        notice(tx, id, format!("error reading '{display}': Is a directory"), true)?;
        drop(guard.take());
        return send(tx, SourceEvent::Eof { file: id });
    }

    let mut pos: u64 = 0;
    let mut partial: Vec<u8> = Vec::new();

    match o.lines {
        LinesSpec::Last(n) => match read_last_lines(&mut file, n.max(o.train_lines))
            .with_context(|| format!("error reading '{display}'"))
        {
            Ok((mut lines, trailing_nl, end)) => {
                if !trailing_nl && o.follow {
                    if let Some(last) = lines.pop() {
                        partial = last;
                    }
                }
                emit_window(id, lines, n, trailing_nl || o.follow, tx)?;
                pos = end;
            }
            Err(e) => notice(tx, id, format!("{e:#}"), true)?,
        },
        LinesSpec::FromLine(k) => {
            let mut reader = BufReader::new(&file);
            let mut buf = Vec::new();
            let mut i = 0usize;
            loop {
                buf.clear();
                let r = match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(r) => r,
                    Err(e) => {
                        notice(tx, id, format!("error reading '{display}': {e}"), true)?;
                        break;
                    }
                };
                pos += r as u64;
                i += 1;
                let complete = buf.last() == Some(&b'\n');
                if !complete && o.follow {
                    partial = std::mem::take(&mut buf);
                    break;
                }
                if complete {
                    buf.pop();
                }
                if i >= k {
                    let bytes = std::mem::take(&mut buf);
                    let line = if complete { LogLine::from_bytes(bytes) } else { LogLine::unterminated(bytes) };
                    send(tx, SourceEvent::Line { file: id, line, live: false })?;
                }
            }
        }
    }

    send(tx, SourceEvent::CaughtUp { file: id })?;
    drop(guard.take());

    if !o.follow {
        return send(tx, SourceEvent::Eof { file: id });
    }

    let (wake_tx, wake_rx) = std::sync::mpsc::channel::<()>();
    let _watcher = make_watcher(path, wake_tx);
    let mut identity = file.metadata().ok().map(|m| (m.dev(), m.ino()));
    let mut inaccessible = false;

    loop {
        let _ = wake_rx.recv_timeout(o.sleep);
        while wake_rx.try_recv().is_ok() {}
        if tx.is_closed() {
            return None;
        }

        if o.follow_name {
            match std::fs::metadata(path) {
                Err(_) => {
                    if !inaccessible {
                        notice(
                            tx,
                            id,
                            format!("'{display}' has become inaccessible: No such file or directory"),
                            true,
                        )?;
                        inaccessible = true;
                    }
                    continue;
                }
                Ok(m) => {
                    let now = Some((m.dev(), m.ino()));
                    if now != identity {
                        // Whatever the old file still had, it gets printed first.
                        drain(id, &mut file, &mut pos, &mut partial, tx)?;
                        match File::open(path) {
                            Ok(f) => {
                                let what = if inaccessible { "has appeared" } else { "has been replaced" };
                                notice(tx, id, format!("'{display}' {what};  following new file"), false)?;
                                file = f;
                                pos = 0;
                                partial.clear();
                                identity = now;
                            }
                            Err(_) => continue,
                        }
                    }
                    inaccessible = false;
                }
            }
        }

        let len = match file.metadata() {
            Ok(m) => m.len(),
            Err(_) => continue,
        };
        if len < pos {
            notice(tx, id, format!("{display}: file truncated"), false)?;
            pos = 0;
            partial.clear();
        }
        if len > pos {
            drain(id, &mut file, &mut pos, &mut partial, tx)?;
        }
    }
}

fn make_watcher(path: &Path, wake: std::sync::mpsc::Sender<()>) -> Option<notify::RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |_res: notify::Result<notify::Event>| {
        let _ = wake.send(());
    })
    .ok()?;
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;
    Some(watcher)
}

fn drain(id: FileId, file: &mut File, pos: &mut u64, partial: &mut Vec<u8>, tx: &SourceTx) -> Option<()> {
    if file.seek(SeekFrom::Start(*pos)).is_err() {
        return Some(());
    }
    let mut buf = Vec::new();
    let n = match file.read_to_end(&mut buf) {
        Ok(n) => n,
        Err(_) => return Some(()),
    };
    *pos += n as u64;
    partial.extend_from_slice(&buf);
    while let Some(i) = partial.iter().position(|&b| b == b'\n') {
        let mut line: Vec<u8> = partial.drain(..=i).collect();
        line.pop();
        send(tx, SourceEvent::Line { file: id, line: LogLine::from_bytes(line), live: true })?;
    }
    Some(())
}

/// Read the last `k` lines without reading the whole file.
/// Returns (lines, file ended with newline, file length).
pub fn read_last_lines(f: &mut File, k: usize) -> io::Result<(Vec<Vec<u8>>, bool, u64)> {
    const CHUNK: u64 = 64 * 1024;
    let len = f.seek(SeekFrom::End(0))?;
    if len == 0 || k == 0 {
        return Ok((Vec::new(), true, len));
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut start = len;
    let mut newlines = 0usize;
    while newlines <= k && start > 0 {
        let step = CHUNK.min(start);
        start -= step;
        f.seek(SeekFrom::Start(start))?;
        let mut chunk = vec![0u8; step as usize];
        f.read_exact(&mut chunk)?;
        newlines += chunk.iter().filter(|&&b| b == b'\n').count();
        chunk.extend_from_slice(&buf);
        buf = chunk;
    }
    let trailing = buf.last() == Some(&b'\n');
    let body = if trailing { &buf[..buf.len() - 1] } else { &buf[..] };
    let mut lines: Vec<Vec<u8>> = body.split(|&b| b == b'\n').map(<[u8]>::to_vec).collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(k);
    lines.drain(..skip);
    Ok((lines, trailing, len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp(content: &[u8]) -> (PathBuf, File) {
        let p = std::env::temp_dir().join(format!("tailf-r-test-{}", uuid::Uuid::new_v4()));
        File::create(&p).unwrap().write_all(content).unwrap();
        let f = File::open(&p).unwrap();
        (p, f)
    }

    #[test]
    fn last_lines_basic() {
        let (p, mut f) = tmp(b"a\nb\nc\nd\n");
        let (l, nl, len) = read_last_lines(&mut f, 2).unwrap();
        assert_eq!(l, vec![b"c".to_vec(), b"d".to_vec()]);
        assert!(nl);
        assert_eq!(len, 8);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn last_lines_no_trailing_newline_and_more_than_file() {
        let (p, mut f) = tmp(b"a\nb\nc");
        let (l, nl, _) = read_last_lines(&mut f, 10).unwrap();
        assert_eq!(l.len(), 3);
        assert!(!nl);
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn last_lines_across_chunks() {
        let mut s = Vec::new();
        for i in 0..50_000 {
            s.extend_from_slice(format!("line {i}\n").as_bytes());
        }
        let (p, mut f) = tmp(&s);
        let (l, _, _) = read_last_lines(&mut f, 20_000).unwrap();
        assert_eq!(l.len(), 20_000);
        assert_eq!(l[0], b"line 30000".to_vec());
        assert_eq!(l.last().unwrap(), &b"line 49999".to_vec());
        std::fs::remove_file(p).unwrap();
    }
}

// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! Ask a running mount for the state it holds in RAM, over a Unix socket.
//! One request per connection: `<topic> [args]`; the answer is `ok` and the
//! lines, or `err <why>`. Read-only. [PROPOSAL] Text format, for testing.

use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use allocator_stub::{BLOCK, DATA_START};

use super::{Handle, State};

const TIMEOUT: Duration = Duration::from_secs(2);
const TOPICS: &str = "stat | free | files | handles | layout | raw <offset> <len> | all";

/// Where the sockets and daemon logs live. Only this user may enter it.
fn runtime_dir() -> io::Result<PathBuf> {
    // SAFETY: this call cannot fail.
    let uid = unsafe { libc::geteuid() };
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        _ if uid == 0 => PathBuf::from("/run/cafs"),
        Some(d) => Path::new(&d).join("cafs"),
        None => PathBuf::from(format!("/tmp/cafs-{uid}")),
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    // Someone else could have made it first, under /tmp.
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "{} is not private",
            dir.display()
        )));
    }
    Ok(dir)
}

/// The socket for the mount on `dir`. Named by a hash, since socket paths
/// must be short.
pub(crate) fn socket_path(dir: &Path) -> io::Result<PathBuf> {
    let mut h = DefaultHasher::new();
    fs::canonicalize(dir)?.hash(&mut h);
    Ok(runtime_dir()?.join(format!("{:016x}.sock", h.finish())))
}

/// Answer queries on `socket` until the process exits.
pub(crate) fn serve(socket: &Path, state: Arc<Mutex<State>>) -> io::Result<()> {
    let _ = fs::remove_file(socket); // left by a daemon that was killed
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // A client that went away is not the filesystem's problem.
            let _ = answer(stream, &state);
        }
    });
    Ok(())
}

fn answer(mut stream: UnixStream, state: &Mutex<State>) -> io::Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut line = String::new();
    BufReader::new((&stream).take(1024)).read_line(&mut line)?;
    let line = line.trim_end_matches('\n');
    let (what, args) = line.split_once(' ').unwrap_or((line, ""));
    // The lock is released before writing, so a slow reader stalls nothing.
    let report = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .report(what, args);
    match report {
        Ok(text) => write!(stream, "ok\n{text}"),
        Err(why) => writeln!(stream, "err {why}"),
    }
}

impl State {
    /// Offsets and lengths are in bytes.
    fn report(&mut self, what: &str, args: &str) -> Result<String, String> {
        let mut out = String::new();
        match what {
            "stat" => self.stat(&mut out),
            "free" => self.free(&mut out),
            "files" => self.files(&mut out),
            "handles" => self.open_handles(&mut out),
            "layout" => out = self.volume.describe(),
            "raw" => self.raw(args, &mut out)?,
            "all" => {
                out = self.volume.describe();
                self.stat(&mut out);
                self.free(&mut out);
                self.files(&mut out);
                self.open_handles(&mut out);
            }
            _ => return Err(format!("unknown query; use {TOPICS}")),
        }
        Ok(out)
    }

    /// Hex of up to one block, read from the device (or the OS cache).
    fn raw(&mut self, args: &str, out: &mut String) -> Result<(), String> {
        let mut words = args.split_whitespace().map(str::parse::<u64>);
        let (Some(Ok(at)), Some(Ok(len @ 1..=4096)), None) =
            (words.next(), words.next(), words.next())
        else {
            return Err("use: raw <offset> <len up to 4096>".into());
        };
        let mut buf = vec![0; len as usize];
        self.alloc
            .disk()
            .read_at(at.into(), &mut buf)
            .map_err(|e| format!("{e:?}"))?;
        for (i, row) in buf.chunks(16).enumerate() {
            let _ = write!(out, "{:010}:", at + 16 * i as u64);
            for b in row {
                let _ = write!(out, " {b:02x}");
            }
            out.push('\n');
        }
        Ok(())
    }

    fn stat(&self, out: &mut String) {
        let runs = self.alloc.free_runs();
        let used: u128 = self
            .alloc
            .files()
            .iter()
            .map(|e| (e.last_lba - e.first_lba + 1) * BLOCK)
            .sum();
        let count = |f: fn(&Handle) -> bool| self.handles.values().filter(|h| f(h)).count();
        let _ = write!(
            out,
            "pid={}\nuptime_s={}\nblock_size={BLOCK}\ndevice_bytes={}\ndata_start={DATA_START}\n\
             files={}\nused_bytes={used}\nfree_bytes={}\nfree_runs={}\nlargest_free_bytes={}\n\
             handles_write={}\nhandles_read={}\nhandles_done={}\ninodes={}\n",
            std::process::id(),
            self.mounted.elapsed().map_or(0, |d| d.as_secs()),
            self.device_bytes,
            self.alloc.files().len(),
            self.alloc.free_bytes(),
            runs.len(),
            runs.iter().map(|r| r.len).max().unwrap_or(0),
            count(|h| matches!(h, Handle::Write { .. })),
            count(|h| matches!(h, Handle::Read { .. })),
            count(|h| matches!(h, Handle::Done { .. })),
            self.inodes.len(),
        );
    }

    /// Space held by an open write is neither free nor in `files`.
    fn free(&self, out: &mut String) {
        out.push_str("# free: offset length\n");
        for r in self.alloc.free_runs() {
            let _ = writeln!(out, "free {} {}", r.start, r.len);
        }
    }

    fn files(&self, out: &mut String) {
        out.push_str("# file: id offset allocated size name\n");
        for e in self.alloc.files() {
            let _ = writeln!(
                out,
                "file {} {} {} {} {}",
                e.file_id,
                e.first_lba * BLOCK,
                (e.last_lba - e.first_lba + 1) * BLOCK,
                e.len,
                e.name.escape_ascii()
            );
        }
    }

    fn open_handles(&self, out: &mut String) {
        out.push_str("# handle: fh kind inode size [offset allocated]\n");
        let mut all: Vec<_> = self.handles.iter().collect();
        all.sort_by_key(|(fh, _)| **fh);
        for (fh, h) in all {
            let (kind, ino, len, slip) = match h {
                Handle::Write { ino, len, slip, .. } => ("write", ino, len, Some(slip)),
                Handle::Read { ino, len, slip } => ("read", ino, len, Some(slip)),
                Handle::Done { ino, len } => ("done", ino, len, None),
            };
            let at = slip.map_or(String::new(), |s| {
                format!(" {} {}", s.extent.start, s.extent.len)
            });
            let _ = writeln!(out, "handle {fh} {kind} {ino} {len}{at}");
        }
    }
}

/// Send one query to the daemon that serves `dir`.
pub fn query(dir: &Path, request: &str) -> Result<String, String> {
    let none = |e: io::Error| {
        format!(
            "no CAFS daemon found for {} ({e}); if it was mounted with sudo, query with sudo",
            dir.display()
        )
    };
    let mut stream = UnixStream::connect(socket_path(dir).map_err(none)?).map_err(none)?;
    let io_fail = |e: io::Error| format!("query failed: {e}");
    stream
        .set_read_timeout(Some(TIMEOUT * 5))
        .map_err(io_fail)?;
    writeln!(stream, "{request}").map_err(io_fail)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).map_err(io_fail)?;
    match reply.strip_prefix("ok\n") {
        Some(body) => Ok(body.to_string()),
        None => Err(reply.trim_end().to_string()),
    }
}

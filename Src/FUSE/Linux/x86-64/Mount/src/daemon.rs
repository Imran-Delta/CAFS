// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! Start `cafs mount -f` in the background and return once it can be queried.
//! The program is run again rather than forked, which is safe with threads.

use std::fs::{self, File};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::control::socket_path;

pub fn daemonize(device: &Path, dir: &Path) -> Result<(), String> {
    let full = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()));
    // The daemon runs in `/`, so relative paths must be resolved here.
    let (device, dir) = (full(device)?, full(dir)?);
    let fail = |e: std::io::Error| format!("cannot start the daemon: {e}");
    let socket = socket_path(&dir).map_err(fail)?;
    if UnixStream::connect(&socket).is_ok() {
        return Err(format!("CAFS is already mounted on {}", dir.display()));
    }
    let _ = fs::remove_file(&socket);
    let log = socket.with_extension("log");
    let out = File::create(&log).map_err(fail)?;
    let mut cmd = Command::new(std::env::current_exe().map_err(fail)?);
    cmd.args(["mount", "-f"])
        .args([&device, &dir])
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(out.try_clone().map_err(fail)?)
        .stderr(out);
    // SAFETY: `setsid` is safe to call between fork and exec. It detaches the
    // daemon from the terminal, so Ctrl+C or closing it does not kill it.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(fail)?;
    // The socket appears only once the mount is up.
    for _ in 0..300 {
        if UnixStream::connect(&socket).is_ok() {
            println!(
                "mounted {} on {}\npid {}  log {}",
                device.display(),
                dir.display(),
                child.id(),
                log.display()
            );
            return Ok(());
        }
        if child.try_wait().map_err(fail)?.is_some() {
            eprint!("{}", fs::read_to_string(&log).unwrap_or_default());
            return Err("mount failed".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    Err(format!(
        "mount did not come up in 30 s; see {}",
        log.display()
    ))
}

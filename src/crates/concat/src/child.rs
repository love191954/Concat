// SPDX-License-Identifier: AGPL-3.0-or-later
//! Running a helper program that is handed a document on stdin.
//!
//! The director's Node script and the rough cut's Python planner both take a
//! JSON document on stdin and answer on stdout. Each used to write the whole
//! payload first and only then wait for the output: as soon as a payload is
//! larger than a pipe holds, and the helper answers before it has read
//! everything, both sides block and the call never returns (audit
//! 2026-12-23, finding 4). Here the payload goes down a thread of its own
//! while this one reads the output, so neither side waits on the other.

use std::io::Write;
use std::process::{Command, Output, Stdio};

/// A helper's own name for its program on this platform: `node.exe` on
/// Windows, `node` anywhere else.
pub(crate) fn exe(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_owned()
    }
}

/// Runs `command` with `input` on its stdin and waits for it to finish.
///
/// The command's own pipes are set here. The output comes back with whether
/// the payload went down in full: a helper that leaves without reading its
/// stdin breaks the pipe, and its own words on stderr say more than that
/// does - so a caller reads the status first and the write second.
pub(crate) fn run_with_input(
    command: &mut Command,
    input: &[u8],
) -> std::io::Result<(Output, std::io::Result<()>)> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    let payload = input.to_vec();
    let writer = std::thread::spawn(move || {
        let Some(mut pipe) = stdin else {
            return Ok(());
        };
        let written = pipe.write_all(&payload);
        // Dropping the pipe closes it, which is what tells the helper the
        // document is complete.
        drop(pipe);
        written
    });
    // Reads both pipes while the writer is still at work, so a helper that
    // answers as it reads cannot fill a pipe nobody is draining.
    let output = child.wait_with_output()?;
    let sent = writer
        .join()
        .unwrap_or_else(|_| Err(std::io::Error::other("写 stdin 的线程异常结束")));
    Ok((output, sent))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A helper that reads everything and writes it back as it goes: `sort`.
    fn sorter() -> Command {
        let mut command = Command::new(if cfg!(windows) { "cmd" } else { "sort" });
        if cfg!(windows) {
            command.args(["/c", "sort"]);
        }
        command
    }

    /// A helper that leaves at once without reading anything.
    fn leaver() -> Command {
        let mut command = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        if cfg!(windows) {
            command.args(["/c", "exit", "3"]);
        } else {
            command.args(["-c", "exit 3"]);
        }
        command
    }

    #[test]
    fn a_helper_is_named_for_this_platform() {
        assert_eq!(exe("node"), if cfg!(windows) { "node.exe" } else { "node" });
        assert_eq!(
            exe("python"),
            if cfg!(windows) {
                "python.exe"
            } else {
                "python"
            }
        );
    }

    /// The deadlock this module exists for: a payload far larger than a pipe
    /// holds, to a helper that writes while it reads. Writing it all first
    /// and waiting afterwards never returns.
    #[test]
    fn a_payload_larger_than_a_pipe_still_gets_through() {
        let mut payload = Vec::new();
        for index in 0..200_000 {
            payload.extend_from_slice(format!("line-{index:06}\n").as_bytes());
        }
        assert!(payload.len() > 2_000_000, "far more than a pipe holds");
        let started = Instant::now();
        let (out, sent) = run_with_input(&mut sorter(), &payload).expect("the helper runs");
        sent.expect("the whole payload went down");
        assert!(out.status.success(), "{:?}", out.status);
        let lines = out.stdout.iter().filter(|byte| **byte == b'\n').count();
        assert_eq!(lines, 200_000, "every line came back");
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "it took {:?}",
            started.elapsed()
        );
    }

    /// A helper that leaves without reading its stdin must not hold the
    /// call: the pipe breaks, the wait ends, and the status says why.
    #[test]
    fn a_helper_that_leaves_early_ends_the_wait() {
        let payload = vec![b'x'; 4 << 20];
        let started = Instant::now();
        let (out, _sent) = run_with_input(&mut leaver(), &payload).expect("the helper runs");
        assert_eq!(out.status.code(), Some(3));
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "it took {:?}",
            started.elapsed()
        );
    }
}

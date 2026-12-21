//! CLI output that never panics on a closed pipe.
//!
//! `println!`/`eprintln!` panic when the downstream reader
//! goes away (`relora check | head -1`, `relora --help |
//! head`), turning a normal pipeline into a crash with a
//! backtrace note and exit code 101 (audit LOW). All CLI
//! output therefore goes through these helpers:
//!
//! - A broken pipe on stdout is *success*: the consumer
//!   chose to stop reading, so the command keeps its
//!   normal exit code (a `check` that found drift still
//!   exits `1`, a completed `migrate run` still exits
//!   `0`) and later writes fail the same quiet way.
//! - Any other stdout error (e.g. `/dev/full`) is a
//!   command error with a generic message.
//! - Stderr diagnostics are best-effort: write failures
//!   there are ignored, preserving the exit code the
//!   diagnostic was explaining.

/// Writes `text` to stdout (flushed). Broken pipe is
/// `Ok`; other I/O errors are a generic message (never
/// the text itself).
pub fn out_text(text: &str) -> Result<(), String> {
    write_to(&mut std::io::stdout().lock(), text)
}

/// Writes `line` plus a newline to stdout. See
/// [`out_text`] for broken-pipe semantics.
pub fn out_line(line: &str) -> Result<(), String> {
    out_text(&format!("{line}\n"))
}

/// Writes `line` plus a newline to stderr, ignoring all
/// write failures (including broken pipe).
pub fn err_line(line: &str) {
    let _ = write_best_effort(&mut std::io::stderr().lock(), &format!("{line}\n"));
}

/// Writes `text` to stderr, ignoring all write failures.
pub fn err_text(text: &str) {
    let _ = write_best_effort(&mut std::io::stderr().lock(), text);
}

fn write_to(writer: &mut impl std::io::Write, text: &str) -> Result<(), String> {
    match writer
        .write_all(text.as_bytes())
        .and_then(|()| writer.flush())
    {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(_) => Err("failed to write output".to_owned()),
    }
}

fn write_best_effort(writer: &mut impl std::io::Write, text: &str) -> std::io::Result<()> {
    writer
        .write_all(text.as_bytes())
        .and_then(|()| writer.flush())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter(std::io::ErrorKind);

    impl std::io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(self.0))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from(self.0))
        }
    }

    /// Regression (audit LOW): broken pipe is graceful
    /// success, never a panic; other write errors surface.
    #[test]
    fn broken_pipe_is_success_other_errors_surface() {
        assert!(write_to(&mut FailingWriter(std::io::ErrorKind::BrokenPipe), "x").is_ok());
        let err = write_to(
            &mut FailingWriter(std::io::ErrorKind::StorageFull),
            "secret",
        )
        .unwrap_err();
        assert_eq!(err, "failed to write output");
        // Successful write round-trips.
        let mut buf: Vec<u8> = Vec::new();
        write_to(&mut buf, "hello\n").unwrap();
        assert_eq!(buf, b"hello\n");
    }
}

//! The gh CLI as a child process: bounded runs and cancellable line streams.

use ide_core::cli_process::{CliTool, Decoding, Input};
pub(crate) use ide_core::cli_process::{Output, Stream};
use ide_core::{CancellationToken, IdeResult};
use std::process::Command;
use std::time::Duration;

const GH: CliTool = CliTool::new("gh", Decoding::Utf8Lossy);

/// Runs `cmd` to completion. Fails when it outlives `timeout` or `cancel` fires;
/// a non-zero exit is reported in [`Output::success`], not as an error.
pub(crate) fn run(cmd: Command, timeout: Duration, cancel: Option<&CancellationToken>) -> IdeResult<Output> {
    GH.run(cmd, timeout, cancel)
}

/// [`run`] with `input` written to the child's stdin (then closed).
pub(crate) fn run_with_input(
    cmd: Command,
    input: Option<&str>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> IdeResult<Output> {
    GH.run_with_input(cmd, input.map(Input::Threaded), timeout, cancel)
}

/// Runs `cmd`, handing every output line to `on_line` until it exits or `cancel`
/// fires. Returns whether it exited successfully plus the last stderr lines.
pub(crate) fn stream(
    cmd: Command,
    cancel: &CancellationToken,
    on_line: &mut dyn FnMut(Stream, String),
) -> IdeResult<(bool, Vec<String>)> {
    GH.stream(cmd, cancel, on_line)
}


//! Parallelism for build tools whose default is one compiler process at a time.
//!
//! `cmake --build` with a Makefile generator (the default) compiles one file at a
//! time unless it is given `-j N`; the IDE asks for one job per logical CPU. A count
//! the user wrote into the build arguments is left alone.

/// Jobs a native build tool gets when the user did not choose a count.
pub fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(1, |jobs| jobs.get())
}

/// Appends `-j <jobs>` unless `args` already carries the user's own count. The count
/// goes before a `--` separator, so cmake's own options stay cmake's and the native
/// build tool's options stay last.
pub fn append_default_jobs(args: &mut Vec<String>) {
    if args.iter().any(|arg| is_jobs_flag(arg)) {
        return;
    }
    let jobs = default_jobs().to_string();
    let at = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    args.splice(at..at, ["-j".to_owned(), jobs]);
}

/// `-j`, `-j8`, `--parallel`, `--parallel=8`, `--jobs`, `--jobs=8`.
fn is_jobs_flag(arg: &str) -> bool {
    let count = |rest: &str| rest.chars().all(|c| c.is_ascii_digit());
    arg.strip_prefix("-j").is_some_and(count)
        || arg.strip_prefix("--parallel=").is_some_and(count)
        || arg.strip_prefix("--jobs=").is_some_and(count)
        || arg == "--parallel"
        || arg == "--jobs"
}


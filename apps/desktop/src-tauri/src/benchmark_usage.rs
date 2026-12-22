//! Process counters for isolated macOS benchmark tests.

/// Return user and system CPU time in microseconds and peak resident bytes.
pub(super) fn process_usage() -> (i64, i64) {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage initializes the supplied buffer on success.
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    // SAFETY: the call above succeeded.
    let usage = unsafe { usage.assume_init() };
    let micros = |t: libc::timeval| t.tv_sec * 1_000_000 + i64::from(t.tv_usec);
    (
        micros(usage.ru_utime) + micros(usage.ru_stime),
        usage.ru_maxrss,
    )
}

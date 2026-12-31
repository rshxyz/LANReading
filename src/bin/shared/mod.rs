#[expect(unsafe_code, reason = "Linux close_range is exposed through libc")]
pub fn close_inherited_fds() -> bool {
    // SAFETY: The new worker process has its own descriptor table and has not
    // acquired any Rust-owned descriptors. Preserve standard I/O for the protocol
    // and close every other descriptor before the sandbox or archive code runs.
    unsafe { libc::close_range(3, libc::c_uint::MAX, 0) == 0 }
}

fn main() -> std::process::ExitCode {
    if !close_inherited_fds() {
        return std::process::ExitCode::FAILURE;
    }
    match lanreading::decoder::serve() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => std::process::ExitCode::FAILURE,
    }
}

#[expect(unsafe_code, reason = "Linux close_range is exposed through libc")]
fn close_inherited_fds() -> bool {
    // SAFETY: The new decoder process has its own descriptor table and has not
    // acquired any Rust-owned descriptors. Preserve standard I/O for the protocol
    // and close every other descriptor before the sandbox or archive code runs.
    unsafe { libc::close_range(3, libc::c_uint::MAX, 0) == 0 }
}

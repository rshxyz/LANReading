fn main() -> std::process::ExitCode {
    if !close_inherited_fds() {
        return std::process::ExitCode::FAILURE;
    }
    let mut args = std::env::args_os().skip(1);
    let large = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(arg), None) if arg == "--large-image" => true,
        _ => return std::process::ExitCode::FAILURE,
    };
    match lanreading::decoder::serve(large) {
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

#[cfg(test)]
mod tests {
    use std::{
        io,
        os::{fd::OwnedFd, unix::net::UnixStream},
        process::{Command, Stdio},
        ptr,
    };

    #[test]
    fn decoder_denies_executable_memory_requests() {
        const CHILD: &str = "LANREADING_DECODER_MEMORY_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert!(super::close_inherited_fds());
            lanreading::decoder::serve(false).expect("enforce the decoder sandbox and read EOF");
            assert_memory_protection_policy();
            // The sandbox remains active until this subprocess exits.
            std::process::exit(0);
        }

        let (input, peer) = UnixStream::pair().expect("open worker control socket");
        drop(peer);
        let input: OwnedFd = input.into();
        let status = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "tests::decoder_denies_executable_memory_requests",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdin(Stdio::from(input))
            .stdout(Stdio::null())
            .status()
            .expect("run sandboxed test subprocess");
        assert!(status.success());
    }

    #[expect(unsafe_code, reason = "exercise memory protection flags through libc")]
    fn assert_memory_protection_policy() {
        let read_write = libc::PROT_READ | libc::PROT_WRITE;
        // Seccomp rejects executable protection before the kernel validates the call.
        // SAFETY: A zero-length mapping and an unaligned address cannot change any
        // mappings. No pointer is dereferenced.
        unsafe {
            for (protection, expected_error) in [
                (read_write, libc::EINVAL),
                (read_write | libc::PROT_EXEC, libc::EPERM),
            ] {
                let mapping = libc::mmap(
                    ptr::null_mut(),
                    0,
                    protection,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                );
                let error = io::Error::last_os_error();
                assert_eq!(mapping, libc::MAP_FAILED);
                assert_eq!(error.raw_os_error(), Some(expected_error), "mmap");

                let result = libc::mprotect(ptr::without_provenance_mut(1), 1, protection);
                let error = io::Error::last_os_error();
                assert_eq!(result, -1);
                assert_eq!(error.raw_os_error(), Some(expected_error), "mprotect");
            }
        }
    }
}

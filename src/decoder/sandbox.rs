use crate::{Error, Result};
use landlock::{
    ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetStatus,
    Scope,
};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch, apply_filter,
};
use std::{collections::BTreeMap, os::fd::AsRawFd};

pub(super) fn restrict(data_limit: u64) -> Result<()> {
    check_inherited_fds()?;
    crate::process::disable_core_dumps()?;
    // hardened_malloc reserves a large virtual address range. Limit writable data instead.
    limit(Resource::Data, data_limit)?;
    let status = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V6))
        .and_then(|rules| rules.handle_access(AccessNet::from_all(ABI::V6)))
        .and_then(|rules| rules.scope(Scope::from_all(ABI::V6)))
        .and_then(|rules| rules.create())
        .and_then(|rules| rules.restrict_self())
        .map_err(|_| Error::Sandbox)?;
    if status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs {
        return Err(Error::Sandbox);
    }
    filter_syscalls()
}

fn check_inherited_fds() -> Result<()> {
    use rustix::fs::{Dir, Mode, OFlags, open};

    let fd = open(
        "/proc/self/fd",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Error::Sandbox)?;
    let directory_fd = fd.as_raw_fd().to_string();
    for entry in Dir::new(fd).map_err(|_| Error::Sandbox)? {
        let entry = entry.map_err(|_| Error::Sandbox)?;
        let name = entry.file_name().to_bytes();
        if !matches!(name, b"." | b".." | b"0" | b"1" | b"2") && name != directory_fd.as_bytes() {
            return Err(Error::Sandbox);
        }
    }
    Ok(())
}

pub(super) fn limit(resource: Resource, wanted: u64) -> Result<()> {
    let current = getrlimit(resource);
    let value = current.current.map_or(wanted, |value| wanted.min(value));
    setrlimit(
        resource,
        Rlimit {
            current: Some(value),
            maximum: Some(value),
        },
    )
    .map_err(|_| Error::Sandbox)
}

fn filter_syscalls() -> Result<()> {
    // Only the inherited control socket, passed read descriptors, allocation, and
    // process exit are needed after initialization. No socket creation or exec.
    let calls = [
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_pread64,
        libc::SYS_lseek,
        libc::SYS_fstat,
        libc::SYS_fcntl,
        libc::SYS_close,
        libc::SYS_recvmsg,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_brk,
        libc::SYS_getrandom,
        libc::SYS_futex,
        libc::SYS_clock_gettime,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_sched_yield,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigaction,
        libc::SYS_sigaltstack,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ];
    let mut rules: BTreeMap<_, _> = calls.into_iter().map(|call| (call, Vec::new())).collect();
    // Both calls take the protection flags as their third argument.
    let non_executable = SeccompCondition::new(
        2,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::MaskedEq(libc::PROT_EXEC as u64),
        0,
    )
    .map_err(|_| Error::Sandbox)?;
    let rule = SeccompRule::new(vec![non_executable]).map_err(|_| Error::Sandbox)?;
    rules.insert(libc::SYS_mmap, vec![rule.clone()]);
    rules.insert(libc::SYS_mprotect, vec![rule]);

    let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(|_| Error::Sandbox)?;
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        arch,
    )
    .map_err(|_| Error::Sandbox)?;
    let program: BpfProgram = filter.try_into().map_err(|_| Error::Sandbox)?;
    apply_filter(&program).map_err(|_| Error::Sandbox)
}

#[cfg(test)]
mod tests {
    use super::restrict;
    use std::{
        fs::File,
        io::Read,
        os::unix::net::UnixStream,
        process::{Command, Stdio},
    };

    #[test]
    fn worker_policy_allows_existing_descriptors_and_denies_new_access() {
        const CHILD: &str = "LANREADING_SANDBOX_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let path = std::env::current_exe().expect("worker test executable");
            restrict(super::super::WORKER_DATA_LIMIT).expect("enforce decoder sandbox");
            let mut magic = [0; 4];
            std::io::stdin()
                .read_exact(&mut magic)
                .expect("read allowed descriptor");
            assert_eq!(&magic, b"\x7fELF");
            assert!(
                matches!(File::open(path), Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied)
            );
            assert!(
                matches!(UnixStream::pair(), Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied)
            );
            // The harness needs to join threads and report output after the test.
            std::process::exit(0);
        }
        let path = std::env::current_exe().expect("test executable");
        let file = File::open(&path).expect("open inherited test input");
        // The production executable closes inherited descriptors before calling restrict().
        let status = Command::new("/bin/bash")
            .args([
                "-ec",
                r#"
                    for entry in /proc/self/fd/*; do
                        descriptor=${entry##*/}
                        if (( descriptor > 2 )); then
                            exec {descriptor}<&-
                        fi
                    done
                    exec "$@"
                "#,
                "sandbox-test",
            ])
            .arg(path)
            .args([
                "--exact",
                "decoder::sandbox::tests::worker_policy_allows_existing_descriptors_and_denies_new_access",
            ])
            .env(CHILD, "1")
            .stdin(Stdio::from(file))
            .status()
            .expect("start sandbox test subprocess");
        assert!(status.success());
    }
}

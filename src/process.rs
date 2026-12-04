use crate::{Error, Result};
use rustix::process::{DumpableBehavior, Resource, Rlimit, set_dumpable_behavior, setrlimit};

/// Disable core files and piped core dumps before loading private data.
pub fn disable_core_dumps() -> Result<()> {
    setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )
    .map_err(|_| Error::Sandbox)?;
    set_dumpable_behavior(DumpableBehavior::NotDumpable).map_err(|_| Error::Sandbox)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn disables_core_files_and_piped_core_dumps() {
        const CHILD: &str = "LANREADING_CORE_DUMP_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            disable_core_dumps().expect("disable core dumps");
            assert_eq!(rustix::process::getrlimit(Resource::Core).maximum, Some(0));
            assert!(matches!(
                rustix::process::dumpable_behavior(),
                Ok(DumpableBehavior::NotDumpable)
            ));
            return;
        }
        let status = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "process::tests::disables_core_files_and_piped_core_dumps",
            ])
            .env(CHILD, "1")
            .status()
            .expect("run the core-dump test in a subprocess");
        assert!(status.success());
    }
}

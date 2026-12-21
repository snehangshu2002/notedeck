//! Keeps programs that process untrusted documents from changing files anywhere but in folders
//! given to them, with Landlock (Linux 5.13 or later).
//!
//! TeX needs this: Tectonic writes `\openout` files wherever the document says, and LuaTeX lets
//! it delete files. Neither has an option against it. Reading is not restricted.
//!
//! Other systems, and Linux kernels without Landlock, run the program unconfined.

use std::path::PathBuf;
use std::process::Command;

/// Let `cmd` create, change and delete files only below `dirs` (which must exist).
/// An error means the confinement could not be set up although the system has it: don't run `cmd`.
#[cfg(target_os = "linux")]
pub fn writable_only(cmd: &mut Command, dirs: &[PathBuf]) -> std::io::Result<()> {
    use std::io::Error;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;

    // linux/landlock.h
    const CREATE_RULESET_VERSION: libc::c_uint = 1;
    const RULE_PATH_BENEATH: libc::c_int = 1;
    const WRITE_FILE: u64 = 1 << 1;
    /// Remove and make entries of every type (bits 4 to 12).
    const CHANGE_DIR: u64 = 0x1ff0;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;
    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }
    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    // SAFETY: with this flag the call only reports the supported version.
    let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<RulesetAttr>(), 0usize, CREATE_RULESET_VERSION) };
    if abi < 1 {
        return Ok(()); // not supported, or switched off
    }
    let on_files = WRITE_FILE | if abi >= 3 { TRUNCATE } else { 0 };
    let all = on_files | CHANGE_DIR | if abi >= 2 { REFER } else { 0 };

    let attr = RulesetAttr { handled_access_fs: all };
    // SAFETY: `attr` is valid for the size given.
    let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr as *const RulesetAttr, std::mem::size_of::<RulesetAttr>(), 0u32) };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: a new file descriptor that nothing else owns.
    let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let null = PathBuf::from("/dev/null");
    for (path, access) in dirs.iter().map(|d| (d, all)).chain([(&null, on_files)]) {
        let target = std::fs::File::options().read(true).custom_flags(libc::O_PATH | libc::O_CLOEXEC).open(path)?;
        let rule = PathBeneathAttr { allowed_access: access, parent_fd: target.as_raw_fd() };
        // SAFETY: `rule` and both descriptors are valid during the call.
        let res = unsafe { libc::syscall(libc::SYS_landlock_add_rule, ruleset.as_raw_fd(), RULE_PATH_BENEATH, &rule as *const PathBeneathAttr, 0u32) };
        if res != 0 {
            return Err(Error::last_os_error());
        }
    }
    // SAFETY: the closure only makes system calls, which is allowed between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0u32) != 0
            {
                return Err(Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn writable_only(_cmd: &mut Command, _dirs: &[PathBuf]) -> std::io::Result<()> {
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_confined_program_changes_only_the_given_folders() {
        let dir = crate::fsutil::tests::temp_dir("confine");
        let (inside, outside) = (dir.join("in"), dir.join("out"));
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "old").unwrap();
        let mut cmd = Command::new("sh");
        cmd.current_dir(&inside).arg("-c").arg(
            "echo a > a; mkdir d; mv a d/b; echo x > /dev/null || echo > no-null
             echo x > ../out/new; echo x > ../out/keep; rm ../out/keep; mv d/b ../out/moved; cat ../out/keep > read",
        );
        cmd.stderr(std::process::Stdio::null());
        writable_only(&mut cmd, &[inside.clone()]).unwrap();
        cmd.status().unwrap();
        assert!(inside.join("d/b").is_file() && !inside.join("no-null").exists());
        assert_eq!(std::fs::read_to_string(inside.join("read")).unwrap(), "old", "reading still works");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert_eq!(std::fs::read_to_string(outside.join("keep")).unwrap(), "old");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

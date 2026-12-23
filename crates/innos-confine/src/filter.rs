//! Kernel features that reach past the other walls, like the key store every program of the same
//! person shares.

use std::io;

use crate::sys::check;

#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;

const REFUSED: [libc::c_long; 18] = [
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_keyctl,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_pivot_root,
    libc::SYS_open_tree,
    libc::SYS_move_mount,
    libc::SYS_fsopen,
    libc::SYS_fspick,
    libc::SYS_mount_setattr,
    libc::SYS_setns,
];
// Browsers put their pages in user, process and network namespaces. No app needs the others.
const NAMESPACES: libc::c_int =
    libc::CLONE_NEWNS | libc::CLONE_NEWCGROUP | libc::CLONE_NEWUTS | libc::CLONE_NEWIPC;
const NEW_TIME: libc::c_int = 0x80;

const LOAD: u16 = 0x20;
const JUMP_EQUAL: u16 = 0x15;
#[cfg(target_arch = "x86_64")]
const JUMP_AT_LEAST: u16 = 0x35;
const JUMP_ANY_BIT: u16 = 0x45;
const RETURN: u16 = 0x06;
const ALLOW: u32 = 0x7fff_0000;
const REFUSE: u32 = 0x0005_0000 | libc::EPERM as u32;
const MISSING: u32 = 0x0005_0000 | libc::ENOSYS as u32;
const FIRST_ARGUMENT: u32 = 16;
const KILL: u32 = 0x8000_0000;

fn step(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}

/// Needs `no_new_privs`, and stays on in everything started afterwards.
pub fn apply() -> io::Result<()> {
    let mut program = vec![
        step(LOAD, 0, 0, 4),
        step(JUMP_EQUAL, 1, 0, ARCH),
        step(RETURN, 0, 0, KILL),
        step(LOAD, 0, 0, 0),
    ];
    // The x32 calls are the same ones under other numbers.
    #[cfg(target_arch = "x86_64")]
    program.extend([
        step(JUMP_AT_LEAST, 0, 1, 0x4000_0000),
        step(RETURN, 0, 0, KILL),
    ]);
    for call in REFUSED {
        program.extend([
            step(JUMP_EQUAL, 0, 1, call as u32),
            step(RETURN, 0, 0, REFUSE),
        ]);
    }
    // A filter can't see the flags of clone3, and without it everything falls back to clone.
    program.extend([
        step(JUMP_EQUAL, 0, 1, libc::SYS_clone3 as u32),
        step(RETURN, 0, 0, MISSING),
    ]);
    for (call, flags) in [
        (libc::SYS_clone, NAMESPACES),
        (libc::SYS_unshare, NAMESPACES | NEW_TIME),
    ] {
        program.extend([
            step(JUMP_EQUAL, 0, 4, call as u32),
            step(LOAD, 0, 0, FIRST_ARGUMENT),
            step(JUMP_ANY_BIT, 0, 1, flags as u32),
            step(RETURN, 0, 0, REFUSE),
            step(RETURN, 0, 0, ALLOW),
        ]);
    }
    program.push(step(RETURN, 0, 0, ALLOW));
    let filter = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_mut_ptr(),
    };
    check(unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &filter) })
        .map(drop)
}

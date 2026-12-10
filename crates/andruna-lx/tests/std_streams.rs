//! The standard descriptors of a process without a standard input, as sysd
//! starts an app's. One test in its own process: it changes the process's
//! standard handles and its descriptor table.

use andruna_lx::UserBuf;
use andruna_lx::fd::FDS;
use andruna_lx::fs;
use andruna_lx::linux::fcntl::{AT_FDCWD, O_RDONLY};
use andruna_lx::linux::stat::S_IFCHR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::{STD_INPUT_HANDLE, SetStdHandle};

#[test]
fn a_missing_standard_input_is_dev_null() {
    // SAFETY: only this process's record of its standard input changes.
    unsafe { SetStdHandle(STD_INPUT_HANDLE, HANDLE::default()) }.unwrap();
    fs::stream::install_std_streams().unwrap();
    assert_eq!(FDS.open_fds(), [0, 1, 2]);

    // /dev/null: character device 1:3, always at its end.
    let st = fs::fstat(0).unwrap();
    assert_eq!(st.mode & 0o170000, S_IFCHR);
    assert_eq!(st.rdev, 0x103);
    let mut b = [0u8; 4];
    assert_eq!(fs::read(0, UserBuf::from_mut(&mut b)), Ok(0));
    assert_eq!(FDS.cloexec(0), Ok(false));

    // What the process opens next does not become its standard input.
    let fd = fs::openat(AT_FDCWD, b"/dev/zero", O_RDONLY, 0).unwrap();
    assert_eq!(fd, 3);
    fs::close(fd).unwrap();
}

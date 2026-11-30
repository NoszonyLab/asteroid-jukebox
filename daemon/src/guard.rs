//! `jukebox-guard`: starts Soloist so that the Wi-Fi cannot see or reach it.
//! Soloist announces itself for as long as it runs, and has no option against
//! it.
//!
//! This program is setgid `soloist`. The packets of that group are filtered by
//! `jukebox-rules.service`, and a system-call filter leaves it IPv4 only, so
//! that one set of rules is enough. Both are tried out first: without them
//! Soloist does not start.
//!
//! `jukebox-guard --test` only tries; `jukebox-guard <parent> <argument>...`
//! starts Soloist, which ends with the parent.

use std::{
    ffi::CString,
    fs, io,
    mem::size_of,
    net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    os::unix::{ffi::OsStringExt as _, fs::MetadataExt as _, process::CommandExt as _},
    process::{Command, exit},
    time::Duration,
};

mod guard_exit;
use guard_exit::Exit;

const SOLOIST: &str = "/opt/soloist/soloist";
const GROUP: &str = "soloist";
/// The rules drop what Soloist's group sends to and answers from here.
const CANARY: Ipv4Addr = Ipv4Addr::new(127, 83, 80, 79);
const CANARY_WAIT: Duration = Duration::from_millis(400);
const FAST_OPEN: &str = "/proc/sys/net/ipv4/tcp_fastopen";
const FAST_OPEN_SERVER: u32 = 2;

type Result<T> = std::result::Result<T, (Exit, String)>;

fn os(what: &str) -> String {
    format!("{what}: {}", io::Error::last_os_error())
}

/// The group of this process, real, effective and saved, and no way back.
fn take_group() -> Result<()> {
    let name = CString::new(GROUP).unwrap_or_default();
    // SAFETY: a valid name; the answer is read before any other call.
    let wanted = unsafe {
        let entry = libc::getgrnam(name.as_ptr());
        if entry.is_null() {
            return Err((Exit::Group, format!("there is no group {GROUP}")));
        }
        (*entry).gr_gid
    };
    // SAFETY: no pointers but to local variables.
    unsafe {
        if libc::getegid() != wanted {
            return Err((Exit::Group, "not installed as the group's".into()));
        }
        if libc::setresgid(wanted, wanted, wanted) != 0 {
            return Err((Exit::Group, os("setresgid")));
        }
        let (mut real, mut effective, mut saved) = (0, 0, 0);
        if libc::getresgid(&mut real, &mut effective, &mut saved) != 0
            || [real, effective, saved] != [wanted; 3]
        {
            return Err((Exit::Group, "the group did not stay".into()));
        }
        if libc::geteuid() == 0 || libc::getuid() == 0 {
            return Err((Exit::Group, "not for root, whom no filter holds".into()));
        }
    }
    Ok(())
}

/// Sockets made before the group was taken are not filtered.
fn drop_descriptors() -> Result<()> {
    let open: Vec<i32> = fs::read_dir("/proc/self/fd")
        .map_err(|error| (Exit::Filter, format!("/proc/self/fd: {error}")))?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    for descriptor in open {
        if descriptor > 2 {
            // SAFETY: nothing here owns a descriptor at this point; the one
            // of the directory is closed already.
            unsafe { libc::close(descriptor) };
            continue;
        }
        let mut domain: libc::c_int = 0;
        let mut length = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: the pointers are to local variables of the given size.
        let socket = unsafe {
            libc::getsockopt(
                descriptor,
                libc::SOL_SOCKET,
                libc::SO_DOMAIN,
                (&raw mut domain).cast(),
                &raw mut length,
            ) == 0
        };
        if socket && domain != libc::AF_UNIX {
            return Err((Exit::Filter, "a standard stream is a network socket".into()));
        }
    }
    Ok(())
}

#[cfg(target_arch = "arm")]
mod arch {
    pub const AUDIT: u32 = 0x4000_0028;
    /// `socketcall` is of the old ABI only, but costs nothing to refuse.
    pub const SOCKETCALL: Option<u32> = Some(102);
    pub const X32: Option<u32> = None;
}
#[cfg(target_arch = "aarch64")]
mod arch {
    pub const AUDIT: u32 = 0xc000_00b7;
    pub const SOCKETCALL: Option<u32> = None;
    pub const X32: Option<u32> = None;
}
#[cfg(target_arch = "x86_64")]
mod arch {
    pub const AUDIT: u32 = 0xc000_003e;
    pub const SOCKETCALL: Option<u32> = None;
    pub const X32: Option<u32> = Some(0x4000_0000);
}

const IO_URING_SETUP: u32 = 425;

/// Where `struct seccomp_data` has the number, the architecture and the low
/// half of an argument (little endian).
const NUMBER: u32 = 0;
const ARCHITECTURE: u32 = 4;
const fn argument(index: u32) -> u32 {
    16 + 8 * index
}

fn statement(code: u32, value: u32) -> libc::sock_filter {
    libc::sock_filter {
        code: code as u16,
        jt: 0,
        jf: 0,
        k: value,
    }
}

/// The next `skip` statements are left out unless the test holds.
fn unless(test: u32, value: u32, skip: u8) -> libc::sock_filter {
    libc::sock_filter {
        code: (libc::BPF_JMP | test | libc::BPF_K) as u16,
        jt: 0,
        jf: skip,
        k: value,
    }
}

/// The next `skip` statements are left out if it is that value.
fn skip_if(value: u32, skip: u8) -> libc::sock_filter {
    libc::sock_filter {
        code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
        jt: skip,
        jf: 0,
        k: value,
    }
}

fn program() -> Vec<libc::sock_filter> {
    let load = |offset| statement(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, offset);
    let answer = |value| statement(libc::BPF_RET | libc::BPF_K, value);
    let refuse = |error: i32| answer(libc::SECCOMP_RET_ERRNO | error as u32);
    let mut filter = vec![
        load(ARCHITECTURE),
        skip_if(arch::AUDIT, 1),
        answer(libc::SECCOMP_RET_KILL_PROCESS),
        load(NUMBER),
        // Makes sockets without the call below.
        unless(libc::BPF_JEQ, IO_URING_SETUP, 1),
        refuse(libc::ENOSYS),
    ];
    if let Some(number) = arch::SOCKETCALL {
        filter.extend([unless(libc::BPF_JEQ, number, 1), refuse(libc::ENOSYS)]);
    }
    if let Some(bit) = arch::X32 {
        filter.extend([unless(libc::BPF_JGE, bit, 1), refuse(libc::ENOSYS)]);
    }
    filter.extend([
        skip_if(libc::SYS_socket as u32, 1),
        answer(libc::SECCOMP_RET_ALLOW),
        load(argument(0)),
        skip_if(libc::AF_UNIX as u32, 8),
        skip_if(libc::AF_NETLINK as u32, 7),
        skip_if(libc::AF_INET as u32, 1),
        refuse(libc::EAFNOSUPPORT),
        // Multipath TCP listens with a socket that has no owner.
        load(argument(2)),
        skip_if(0, 3),
        skip_if(libc::IPPROTO_TCP as u32, 2),
        skip_if(libc::IPPROTO_UDP as u32, 1),
        refuse(libc::EPROTONOSUPPORT),
        answer(libc::SECCOMP_RET_ALLOW),
    ]);
    filter
}

fn filter_calls() -> Result<()> {
    let mut filter = program();
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: the program outlives the calls, which copy it.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err((Exit::Filter, os("no_new_privs")));
        }
        if libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            &raw const program,
        ) != 0
        {
            return Err((Exit::Filter, os("seccomp")));
        }
    }
    Ok(())
}

fn refused(family: i32, protocol: i32, error: i32) -> Result<()> {
    // SAFETY: no pointers; a socket that should not be is left to the exit.
    let made = unsafe { libc::socket(family, libc::SOCK_STREAM, protocol) };
    if made < 0 && io::Error::last_os_error().raw_os_error() == Some(error) {
        return Ok(());
    }
    Err((
        Exit::Filter,
        format!("a socket of family {family}, protocol {protocol} is not refused"),
    ))
}

/// Whether a server of this process can be reached at an address of its own.
fn reachable(address: Ipv4Addr) -> io::Result<bool> {
    let listener = TcpListener::bind((address, 0))?;
    match TcpStream::connect_timeout(&listener.local_addr()?, CANARY_WAIT) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::TimedOut => Ok(false),
        Err(error) => Err(error),
    }
}

/// The address is the machine's own, so this needs no network and tells
/// nothing to one.
fn try_rules() -> Result<()> {
    let failed = |what: String| (Exit::Rules, what);
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| failed(e.to_string()))?;
    match socket.send_to(&[0], (CANARY, 9)) {
        Err(error) if error.raw_os_error() == Some(libc::EPERM) => {}
        sent => return Err(failed(format!("a datagram was not stopped: {sent:?}"))),
    }
    // Otherwise silence would prove nothing.
    if !reachable(Ipv4Addr::LOCALHOST).map_err(|e| failed(e.to_string()))? {
        return Err(failed("the loopback does not answer".into()));
    }
    if reachable(CANARY).map_err(|e| failed(e.to_string()))? {
        return Err(failed("a connection was not stopped".into()));
    }
    Ok(())
}

/// With it a connection's first packet is read before it is answered.
fn try_fast_open() -> Result<()> {
    let text = match fs::read_to_string(FAST_OPEN) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err((Exit::FastOpen, format!("{FAST_OPEN}: {error}"))),
    };
    match text.trim().parse::<u32>() {
        Ok(value) if value & FAST_OPEN_SERVER == 0 => Ok(()),
        _ => Err((Exit::FastOpen, format!("{FAST_OPEN} is {}", text.trim()))),
    }
}

fn protect() -> Result<()> {
    take_group()?;
    drop_descriptors()?;
    filter_calls()?;
    refused(libc::AF_INET6, 0, libc::EAFNOSUPPORT)?;
    refused(libc::AF_INET, libc::IPPROTO_MPTCP, libc::EPROTONOSUPPORT)?;
    try_fast_open()?;
    try_rules()
}

/// Soloist must not outlive the daemon that stops it. Set after the group:
/// the kernel forgets it when that changes.
fn follow(parent: i32) -> Result<()> {
    // SAFETY: no pointers.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
            return Err((Exit::Start, os("pdeathsig")));
        }
        if libc::getppid() != parent {
            return Err((Exit::Start, "the daemon is gone".into()));
        }
    }
    Ok(())
}

fn start(parent: i32, arguments: Vec<std::ffi::OsString>) -> Result<()> {
    protect()?;
    follow(parent)?;
    let program = fs::metadata(SOLOIST).map_err(|e| (Exit::Start, format!("{SOLOIST}: {e}")))?;
    // It would leave the group.
    if program.mode() & 0o6000 != 0 {
        return Err((Exit::Start, format!("{SOLOIST} is setuid or setgid")));
    }
    let error = Command::new(SOLOIST).args(arguments).exec();
    Err((Exit::Start, format!("{SOLOIST}: {error}")))
}

fn main() {
    let mut arguments = std::env::args_os().skip(1);
    let first = arguments.next().map(|text| text.into_vec());
    let result = match first.as_deref() {
        Some(b"--test") => protect(),
        Some(text) => match std::str::from_utf8(text).map(str::parse) {
            Ok(Ok(parent)) => start(parent, arguments.collect()),
            _ => Err((Exit::Start, "no parent given".into())),
        },
        None => Err((Exit::Start, "no parent given".into())),
    };
    if let Err((code, text)) = result {
        eprintln!("jukebox-guard: {text}");
        exit(code as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the filter answers.
    fn run(number: u32, architecture: u32, arguments: [u32; 3]) -> u32 {
        let word = |offset: u32| match offset {
            NUMBER => number,
            ARCHITECTURE => architecture,
            16 => arguments[0],
            24 => arguments[1],
            32 => arguments[2],
            _ => panic!("reads {offset}"),
        };
        let (program, mut at, mut value) = (program(), 0, 0);
        loop {
            let step = program[at];
            at += 1;
            let code = u32::from(step.code);
            let jump = |holds: bool| usize::from(if holds { step.jt } else { step.jf });
            if code == libc::BPF_LD | libc::BPF_W | libc::BPF_ABS {
                value = word(step.k);
            } else if code == libc::BPF_RET | libc::BPF_K {
                return step.k;
            } else if code == libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K {
                at += jump(value == step.k);
            } else if code == libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K {
                at += jump(value >= step.k);
            } else {
                panic!("code {code}");
            }
        }
    }

    fn socket(family: i32, protocol: i32) -> u32 {
        let arguments = [family as u32, libc::SOCK_STREAM as u32, protocol as u32];
        run(libc::SYS_socket as u32, arch::AUDIT, arguments)
    }

    fn errno(error: i32) -> u32 {
        libc::SECCOMP_RET_ERRNO | error as u32
    }

    #[test]
    fn only_local_sockets_and_plain_ipv4_are_left() {
        for family in [libc::AF_UNIX, libc::AF_NETLINK, libc::AF_INET] {
            assert_eq!(socket(family, 0), libc::SECCOMP_RET_ALLOW, "{family}");
        }
        // A netlink protocol may have any number.
        assert_eq!(socket(libc::AF_NETLINK, 15), libc::SECCOMP_RET_ALLOW);
        for family in [libc::AF_INET6, libc::AF_PACKET, libc::AF_VSOCK, 43] {
            assert_eq!(socket(family, 0), errno(libc::EAFNOSUPPORT), "{family}");
        }
        for protocol in [libc::IPPROTO_TCP, libc::IPPROTO_UDP] {
            assert_eq!(socket(libc::AF_INET, protocol), libc::SECCOMP_RET_ALLOW);
        }
        for protocol in [libc::IPPROTO_MPTCP, libc::IPPROTO_ICMP, 132] {
            let answer = socket(libc::AF_INET, protocol);
            assert_eq!(answer, errno(libc::EPROTONOSUPPORT), "{protocol}");
        }
    }

    #[test]
    fn other_ways_to_a_socket_are_refused() {
        let call = |number| run(number, arch::AUDIT, [0; 3]);
        assert_eq!(call(IO_URING_SETUP), errno(libc::ENOSYS));
        for number in [arch::SOCKETCALL, arch::X32].into_iter().flatten() {
            assert_eq!(call(number), errno(libc::ENOSYS));
        }
        assert_eq!(call(libc::SYS_openat as u32), libc::SECCOMP_RET_ALLOW);
        assert_eq!(
            run(libc::SYS_socket as u32, 1, [0; 3]),
            libc::SECCOMP_RET_KILL_PROCESS
        );
    }
}

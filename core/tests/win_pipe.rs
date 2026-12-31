//! The control pipe, on a data folder (and so a pipe name) of its own for every test.

#![cfg(windows)]

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tinywispr_core::control::{MAX_MESSAGE, Reply, Request};
use tinywispr_core::win::pipe::{self, CallError};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION};

fn data_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("tw-pipe-{tag}-{}", std::process::id()))
}

const DONE: Reply = Reply::Done { changed: false };

fn open_raw(dir: &std::path::Path) -> File {
    let name = pipe::pipe_name(dir);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match OpenOptions::new().read(true).write(true).open(&name) {
            Ok(f) => return f,
            Err(e) => assert!(Instant::now() < deadline, "{e}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn read_reply(f: &File) -> Reply {
    let mut line = String::new();
    BufReader::new(f).read_line(&mut line).expect("reply");
    serde_json::from_str(&line).expect("json")
}

#[test]
fn round_trip_names_and_a_single_owner() {
    let dir = data_dir("basic");
    assert_eq!(pipe::call(&dir, &Request::Ping), Err(CallError::NotRunning));
    let mut server = pipe::serve(&dir, |request| match request {
        Request::WordsAdd { name, .. } => Reply::error(name),
        _ => DONE,
    })
    .expect("serve");
    // The name is per data folder, not per spelling of it, and cannot be taken twice.
    let other = data_dir("other");
    assert_ne!(pipe::pipe_name(&dir), pipe::pipe_name(&other));
    let shouted = PathBuf::from(format!("{}\\", dir.to_string_lossy().to_uppercase()));
    assert_eq!(pipe::pipe_name(&dir), pipe::pipe_name(&shouted));
    assert!(pipe::serve(&dir, |_| DONE).is_err());
    assert_eq!(
        pipe::call(&other, &Request::Ping),
        Err(CallError::NotRunning)
    );

    let long = "বাংলা ".repeat(20_000);
    let request = Request::WordsAdd {
        name: long.clone(),
        heard: vec![],
    };
    for _ in 0..50 {
        assert_eq!(pipe::call(&dir, &request), Ok(Reply::error(long.clone())));
    }
    server.stop();
    assert_eq!(pipe::call(&dir, &Request::Ping), Err(CallError::NotRunning));
}

#[test]
fn only_this_user_is_allowed() {
    let dir = data_dir("security");
    let _server = pipe::serve(&dir, |_| DONE).expect("serve");
    let client = open_raw(&dir);
    let sddl = unsafe {
        let mut descriptor = std::ptr::null_mut();
        let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let none = std::ptr::null_mut();
        assert_eq!(
            GetSecurityInfo(
                client.as_raw_handle(),
                SE_KERNEL_OBJECT,
                what,
                none,
                none,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            ),
            0
        );
        let mut text: *mut u16 = std::ptr::null_mut();
        assert_ne!(
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                1,
                what,
                &mut text,
                std::ptr::null_mut(),
            ),
            0
        );
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        LocalFree(descriptor);
        out
    };
    let (owner, dacl) = sddl.split_once("D:").expect("dacl");
    let sid = owner.strip_prefix("O:").expect("owner");
    assert!(sid.starts_with("S-1-") || sid == "LA", "{sddl}");
    // Protected, one entry: full access for the owner.
    assert_eq!(dacl, format!("P(A;;FA;;;{sid})"), "{sddl}");
}

#[test]
fn stalled_and_bad_clients_do_not_block_others_or_shutdown() {
    let dir = data_dir("stall");
    let mut server = pipe::serve(&dir, |_| DONE).expect("serve");

    // Every connection taken by someone who says nothing, or only half a request.
    let mut stalled: Vec<File> = (0..4).map(|_| open_raw(&dir)).collect();
    stalled[0].write_all(b"{\"cmd\":").expect("write");
    let start = Instant::now();
    assert_eq!(pipe::call(&dir, &Request::Ping), Ok(DONE));
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    drop(stalled);

    let mut bad = open_raw(&dir);
    bad.write_all(b"nonsense\n").expect("write");
    assert!(matches!(read_reply(&bad), Reply::Error { .. }));
    drop(bad);

    let mut huge = open_raw(&dir);
    let _ = huge.write_all(&vec![b'a'; MAX_MESSAGE + 100]);
    assert!(matches!(read_reply(&huge), Reply::Error { .. }));
    drop(huge);

    // Gone before the answer.
    for _ in 0..20 {
        drop(open_raw(&dir));
    }
    assert_eq!(pipe::call(&dir, &Request::Ping), Ok(DONE));

    let _silent: Vec<File> = (0..4).map(|_| open_raw(&dir)).collect();
    let start = Instant::now();
    server.stop();
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn a_client_that_never_reads_and_a_stuck_or_panicking_handler() {
    let dir = data_dir("noread");
    let (release, wait) = mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let mut server = pipe::serve(&dir, move |request| match request {
        Request::WordsList { .. } => Reply::error("x".repeat(500_000)),
        Request::Show => {
            let _ = wait.lock().map(|w| w.recv_timeout(Duration::from_secs(30)));
            DONE
        }
        Request::WordsRemove { .. } => panic!("on purpose"),
        _ => DONE,
    })
    .expect("serve");

    let mut deaf: Vec<File> = (0..4).map(|_| open_raw(&dir)).collect();
    for f in &mut deaf {
        f.write_all(b"{\"cmd\":\"wordsList\"}\n").expect("write");
    }
    let start = Instant::now();
    assert_eq!(pipe::call(&dir, &Request::Ping), Ok(DONE));
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    drop(deaf);

    let remove = Request::WordsRemove { name: "a".into() };
    assert!(matches!(pipe::call(&dir, &remove), Ok(Reply::Error { .. })));
    assert_eq!(pipe::call(&dir, &Request::Ping), Ok(DONE));

    let mut stuck = open_raw(&dir);
    stuck.write_all(b"{\"cmd\":\"show\"}\n").expect("write");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(pipe::call(&dir, &Request::Ping), Ok(DONE));
    let start = Instant::now();
    server.stop();
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "{:?}",
        start.elapsed()
    );
    let _ = release.send(());
}

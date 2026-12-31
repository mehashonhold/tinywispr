//! The priority guard, alone in its own process because the class belongs to the process.

#![cfg(windows)]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use tinywispr_core::recognizer::{self, Cmd, Job, Out};
use tinywispr_core::win::priority::PriorityBoost;
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS as ABOVE, BELOW_NORMAL_PRIORITY_CLASS as BELOW, GetCurrentProcess,
    GetPriorityClass, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS as NORMAL, SetPriorityClass,
};

fn class() -> u32 {
    unsafe { GetPriorityClass(GetCurrentProcess()) }
}

fn set(class: u32) {
    assert_ne!(unsafe { SetPriorityClass(GetCurrentProcess(), class) }, 0);
}

fn becomes(wanted: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while class() != wanted {
        assert!(Instant::now() < deadline, "priority stayed {:#x}", class());
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn raised_only_while_dictating_and_always_restored() {
    for before in [NORMAL, BELOW] {
        set(before);
        let first = PriorityBoost::new();
        let second = PriorityBoost::new();
        assert_eq!(class(), ABOVE);
        drop(first);
        assert_eq!(class(), ABOVE);
        drop(second);
        assert_eq!(class(), before);
    }

    // A class the user chose that is already higher stays.
    set(HIGH_PRIORITY_CLASS);
    {
        let _boost = PriorityBoost::new();
        assert_eq!(class(), HIGH_PRIORITY_CLASS);
    }
    assert_eq!(class(), HIGH_PRIORITY_CLASS);
    set(NORMAL);

    let panicked = std::panic::catch_unwind(|| {
        let _boost = PriorityBoost::new();
        panic!("on purpose");
    });
    assert!(panicked.is_err());
    assert_eq!(class(), NORMAL);

    // The real worker, on its failure path (no model) so that no model is needed: ended, then aborted,
    // then quit while still recording.
    let dir = std::env::temp_dir().join(format!("tw-priority-{}", std::process::id()));
    let (tx, rx) = mpsc::channel();
    let rec = recognizer::spawn(dir.join("none"), dir.join("recordings"), move |o| {
        let _ = tx.send(o);
    });
    let begin = |id| {
        rec.send(Cmd::Begin(Job {
            id,
            ..Job::default()
        }))
        .expect("begin");
        becomes(ABOVE);
    };

    begin(1);
    rec.send(Cmd::End { id: 1 }).expect("end");
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(10)),
        Ok(Out::Failed { .. })
    ));
    becomes(NORMAL);

    begin(2);
    rec.abort(2);
    becomes(NORMAL);

    begin(3);
    rec.shutdown();
    assert_eq!(class(), NORMAL);
    let _ = std::fs::remove_dir_all(&dir);
}

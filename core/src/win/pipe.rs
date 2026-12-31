//! The control pipe: one request and one reply per connection, a line of JSON each.
//!
//! Only the Windows user who runs TinyWispr can open it, from this machine only, and the client checks that
//! whoever answers is that same user. Every wait has a limit, so a stuck peer cannot hold anything up.

use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, SetEvent, WaitForMultipleObjects,
};

use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

use crate::control::{MAX_MESSAGE, Reply, Request};

/// Connections served at once. One that stalls holds one of these for at most [`PEER_TIMEOUT`].
const INSTANCES: usize = 4;
/// For a client to send its request, to take the reply, and to hang up.
const PEER_TIMEOUT: Duration = Duration::from_secs(2);
/// For the client to find a free connection, and for the whole exchange.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// The pipe of the TinyWispr that uses `data_dir`, in this session.
pub fn pipe_name(data_dir: &Path) -> String {
    let full = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let key = full.to_string_lossy().replace('/', "\\").to_lowercase();
    let hash = Sha256::digest(key.trim_end_matches('\\').as_bytes());
    let id: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    let mut session = 0u32;
    // SAFETY: writes one u32. On failure the session stays 0.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    format!(r"\\.\pipe\tinywispr-{session}-{id}")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Take ownership of a handle returned by Windows, if it is one.
fn owned(handle: HANDLE) -> Option<OwnedHandle> {
    (!handle.is_null() && handle != INVALID_HANDLE_VALUE)
        // SAFETY: a fresh handle that nothing else owns.
        .then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn new_event() -> Option<OwnedHandle> {
    // SAFETY: a manual-reset event without a name.
    owned(unsafe { CreateEventW(null(), 1, 0, null()) })
}

/// The user of a process, as a `TOKEN_USER` with its SID behind it.
struct User(Vec<u64>);

impl User {
    fn of(process: HANDLE) -> Option<Self> {
        let mut token: HANDLE = null_mut();
        // SAFETY: `token` receives a handle that `owned` then closes. The buffer is aligned for
        // TOKEN_USER and as large as the length passed with it.
        unsafe {
            if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let token = owned(token)?;
            let mut buffer = vec![0u64; 32];
            let mut used = 0;
            (GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
                &mut used,
            ) != 0)
                .then_some(Self(buffer))
        }
    }

    fn current() -> Option<Self> {
        // SAFETY: the pseudo handle of our own process.
        Self::of(unsafe { GetCurrentProcess() })
    }

    fn sid(&self) -> PSID {
        // SAFETY: the buffer was filled as a TOKEN_USER and lives as long as `self`.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn sid_string(&self) -> Option<String> {
        let mut text: *mut u16 = null_mut();
        // SAFETY: on success `text` is a terminated string that we free.
        unsafe {
            if ConvertSidToStringSidW(self.sid(), &mut text) == 0 {
                return None;
            }
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Some(out)
        }
    }
}

#[derive(Debug, PartialEq)]
enum IoError {
    Stopped,
    TimedOut,
    TooLong,
    Failed(u32),
}

/// One end of a connection, with the limits every operation on it obeys.
struct Connection<'a> {
    pipe: &'a OwnedHandle,
    done: &'a OwnedHandle,
    stop: &'a OwnedHandle,
}

impl Connection<'_> {
    /// Start an overlapped operation and wait for it, for the stop signal, or for the deadline.
    fn run(
        &self,
        deadline: Option<Instant>,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> Result<u32, IoError> {
        let pipe = self.pipe.as_raw_handle();
        // SAFETY: `overlapped` and the buffer captured by `start` outlive the operation: every way out
        // of here has first waited for it to complete or be cancelled.
        unsafe {
            let mut overlapped: OVERLAPPED = std::mem::zeroed();
            overlapped.hEvent = self.done.as_raw_handle();
            let mut bytes = 0;
            if start(pipe, &mut overlapped) == 0 {
                match GetLastError() {
                    ERROR_IO_PENDING => {}
                    ERROR_PIPE_CONNECTED => return Ok(0),
                    e => return Err(IoError::Failed(e)),
                }
                let handles = [self.stop.as_raw_handle(), self.done.as_raw_handle()];
                let ms = deadline.map_or(u32::MAX, |d| {
                    d.saturating_duration_since(Instant::now()).as_millis() as u32
                });
                let woke = WaitForMultipleObjects(2, handles.as_ptr(), 0, ms);
                if woke != WAIT_OBJECT_0 + 1 {
                    CancelIoEx(pipe, &overlapped);
                    GetOverlappedResult(pipe, &overlapped, &mut bytes, 1);
                    return Err(if woke == WAIT_OBJECT_0 {
                        IoError::Stopped
                    } else {
                        IoError::TimedOut
                    });
                }
            }
            if GetOverlappedResult(pipe, &overlapped, &mut bytes, 1) == 0 {
                return Err(IoError::Failed(GetLastError()));
            }
            Ok(bytes)
        }
    }

    fn read_line(&self, deadline: Instant) -> Result<Vec<u8>, IoError> {
        let mut line = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            // A peer that keeps sending must not outlast the deadline either.
            if Instant::now() >= deadline {
                return Err(IoError::TimedOut);
            }
            let n = self.run(Some(deadline), |pipe, overlapped| unsafe {
                ReadFile(
                    pipe,
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    null_mut(),
                    overlapped,
                )
            })?;
            if n == 0 {
                return Err(IoError::Failed(0));
            }
            let new = &chunk[..n as usize];
            let end = new.iter().position(|&b| b == b'\n');
            line.extend_from_slice(&new[..end.unwrap_or(new.len())]);
            if line.len() >= MAX_MESSAGE {
                return Err(IoError::TooLong);
            }
            if end.is_some() {
                return Ok(line);
            }
        }
    }

    fn write_all(&self, mut data: &[u8], deadline: Instant) -> Result<(), IoError> {
        while !data.is_empty() {
            let n = self.run(Some(deadline), |pipe, overlapped| unsafe {
                WriteFile(
                    pipe,
                    data.as_ptr(),
                    data.len() as u32,
                    null_mut(),
                    overlapped,
                )
            })?;
            if n == 0 {
                return Err(IoError::Failed(0));
            }
            data = &data[n as usize..];
        }
        Ok(())
    }
}

type Handler = Arc<dyn Fn(Request) -> Reply + Send + Sync>;

/// The listening side. Dropping it stops it.
pub struct Server {
    stop: Arc<OwnedHandle>,
    threads: Vec<JoinHandle<()>>,
}

/// Serve the pipe of `data_dir`. `handler` runs on a pipe thread and should give up after a few seconds.
pub fn serve(
    data_dir: &Path,
    handler: impl Fn(Request) -> Reply + Send + Sync + 'static,
) -> Result<Server, String> {
    let name = wide(&pipe_name(data_dir));
    let sid = User::current()
        .and_then(|u| u.sid_string())
        .ok_or("cannot read the current user")?;
    // Owned by us, and a protected list with one entry: this user. Nobody else, not even by inheritance.
    let sddl = wide(&format!("O:{sid}D:P(A;;GA;;;{sid})"));
    let mut pipes = Vec::with_capacity(INSTANCES);
    // SAFETY: the descriptor lives until all instances are created, and is then freed once.
    unsafe {
        let mut descriptor = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(format!(
                "cannot build the pipe security: {}",
                GetLastError()
            ));
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let mut error = None;
        for i in 0..INSTANCES {
            // The first instance fails if anybody else already has the name.
            let first = if i == 0 {
                FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                0
            };
            let pipe = owned(CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                INSTANCES as u32,
                16 * 1024,
                16 * 1024,
                0,
                &attributes,
            ));
            match pipe {
                Some(pipe) => pipes.push(pipe),
                None => {
                    error = Some(format!("cannot create the pipe: {}", GetLastError()));
                    break;
                }
            }
        }
        LocalFree(descriptor);
        if let Some(error) = error {
            return Err(error);
        }
    }

    let stop = Arc::new(new_event().ok_or("cannot create an event")?);
    let handler: Handler = Arc::new(handler);
    let mut server = Server {
        stop,
        threads: Vec::with_capacity(INSTANCES),
    };
    for pipe in pipes {
        let done = new_event().ok_or("cannot create an event")?;
        let (stop, handler) = (server.stop.clone(), handler.clone());
        let thread = thread::Builder::new()
            .name("tinywispr-pipe".into())
            .spawn(move || listen(&pipe, &done, &stop, &handler))
            .map_err(|e| format!("cannot start a pipe thread: {e}"))?;
        server.threads.push(thread);
    }
    Ok(server)
}

fn listen(pipe: &OwnedHandle, done: &OwnedHandle, stop: &OwnedHandle, handler: &Handler) {
    let connection = Connection { pipe, done, stop };
    loop {
        // SAFETY: an overlapped connect on our own instance.
        let connected = connection.run(None, |pipe, overlapped| unsafe {
            ConnectNamedPipe(pipe, overlapped)
        });
        match connected {
            Ok(_) => converse(&connection, handler),
            Err(IoError::Stopped) => return,
            // A client that left before we saw it. The pause keeps a lasting error from spinning.
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
        // SAFETY: our own instance.
        unsafe { DisconnectNamedPipe(pipe.as_raw_handle()) };
    }
}

fn converse(connection: &Connection<'_>, handler: &Handler) {
    let reply = match connection.read_line(Instant::now() + PEER_TIMEOUT) {
        Ok(line) => match serde_json::from_slice::<Request>(&line) {
            Ok(request) => catch_unwind(AssertUnwindSafe(|| handler(request)))
                .unwrap_or_else(|_| Reply::error("TinyWispr could not do that.")),
            Err(_) => Reply::error("TinyWispr did not understand the request."),
        },
        Err(IoError::TooLong) => Reply::error("The request is too long."),
        Err(_) => return,
    };
    let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
    if bytes.len() >= MAX_MESSAGE {
        bytes = serde_json::to_vec(&Reply::error("The reply is too long.")).unwrap_or_default();
    }
    bytes.push(b'\n');
    let deadline = Instant::now() + PEER_TIMEOUT;
    if connection.write_all(&bytes, deadline).is_ok() {
        // Disconnecting throws away what the client has not read, so wait for it to hang up.
        // FlushFileBuffers would do that too, but it waits without any limit.
        let _ = connection.read_line(deadline);
    }
}

impl Server {
    /// Stop listening. Returns within about a second even if a handler is stuck.
    pub fn stop(&mut self) {
        // SAFETY: our own event.
        unsafe { SetEvent(self.stop.as_raw_handle()) };
        let deadline = Instant::now() + STOP_TIMEOUT;
        for thread in self.threads.drain(..) {
            while !thread.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, PartialEq)]
pub enum CallError {
    /// No TinyWispr serves this data folder.
    NotRunning,
    /// One may be running, but the exchange failed. The text is for the user.
    Failed(String),
}

/// Send one request to the running app.
pub fn call(data_dir: &Path, request: &Request) -> Result<Reply, CallError> {
    let failed = |text: &str| CallError::Failed(text.to_string());
    let no_answer = || failed("TinyWispr did not answer.");
    let mut line = serde_json::to_vec(request).map_err(|_| failed("The request is not valid."))?;
    if line.len() >= MAX_MESSAGE {
        return Err(failed("The request is too long."));
    }
    line.push(b'\n');

    let pipe = connect(&wide(&pipe_name(data_dir)))?;
    let server = check_server(&pipe)?;
    if *request == Request::Show {
        // Only the program the user just started may pass on the right to take the foreground.
        // SAFETY: takes a process id by value.
        unsafe { AllowSetForegroundWindow(server) };
    }
    let (done, stop) = new_event().zip(new_event()).ok_or_else(no_answer)?;
    let connection = Connection {
        pipe: &pipe,
        done: &done,
        stop: &stop,
    };
    let deadline = Instant::now() + CALL_TIMEOUT;
    connection
        .write_all(&line, deadline)
        .map_err(|_| no_answer())?;
    let reply = connection.read_line(deadline).map_err(|_| no_answer())?;
    serde_json::from_slice(&reply).map_err(|_| no_answer())
}

fn connect(name: &[u16]) -> Result<OwnedHandle, CallError> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        // SAFETY: `name` is terminated. The server may learn who we are but not act as us.
        let (pipe, error) = unsafe {
            let pipe = owned(CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            ));
            (pipe, GetLastError())
        };
        if let Some(pipe) = pipe {
            return Ok(pipe);
        }
        match error {
            ERROR_FILE_NOT_FOUND => return Err(CallError::NotRunning),
            ERROR_PIPE_BUSY if Instant::now() < deadline => {
                // SAFETY: as above.
                unsafe { WaitNamedPipeW(name.as_ptr(), 100) };
            }
            ERROR_ACCESS_DENIED => {
                return Err(CallError::Failed(
                    "TinyWispr runs as administrator or as another user, so it cannot be reached."
                        .into(),
                ));
            }
            _ => return Err(CallError::Failed("TinyWispr did not answer.".into())),
        }
    }
}

/// Refuse to talk to a pipe that somebody else set up under our name. Returns the server's process id.
fn check_server(pipe: &OwnedHandle) -> Result<u32, CallError> {
    let mut pid = 0;
    // SAFETY: writes one u32; the process handle is closed by `owned`.
    let server = unsafe {
        (GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) != 0)
            .then(|| owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)))
            .flatten()
    }
    .and_then(|process| User::of(process.as_raw_handle()));
    match (server, User::current()) {
        // SAFETY: both SIDs point into live buffers.
        (Some(server), Some(me)) if unsafe { EqualSid(server.sid(), me.sid()) } != 0 => Ok(pid),
        _ => Err(CallError::Failed(
            "The program answering as TinyWispr belongs to another user.".into(),
        )),
    }
}

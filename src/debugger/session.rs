//! The connection of the program with the adapter.
//!
//! A thread reads the requests. It answers those that need no state of the
//! program, so that breakpoints and a pause work while the program runs. The
//! others go to the thread of the program, which takes them while it is stopped.

use super::breakpoints::Breakpoints;
use super::protocol::{self, Sender};
use serde_json::{Value as Json, json};
use std::io::BufReader;
use std::net::{Ipv4Addr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};

pub(crate) struct Session {
    pub sender: Sender,
    breakpoints: Mutex<Breakpoints>,
    /// Takes requests while the program is stopped.
    stopped: Mutex<Option<mpsc::Sender<Json>>>,
    pub pause: AtomicBool,
    /// Whether to stop at errors that the program handles, too.
    pub stop_at_all_errors: AtomicBool,
    pub stop_at_uncaught_errors: AtomicBool,
    pub stop_on_entry: bool,
    started: Mutex<bool>,
    start: Condvar,
}

static SESSION: OnceLock<Arc<Session>> = OnceLock::new();

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Connects with the adapter, if one started this process.
///
/// # Safety
///
/// No other thread may run yet, since this removes a variable from the
/// environment, so that the programs that the program starts do not see it.
pub unsafe fn connect() {
    let Ok(text) = std::env::var(super::VARIABLE) else {
        return;
    };
    unsafe { std::env::remove_var(super::VARIABLE) };
    if let Err(error) = try_connect(&text) {
        eprintln!("error: cannot reach the debug adapter: {error}");
        std::process::exit(1);
    }
}

fn try_connect(text: &str) -> Result<(), String> {
    let mut parts = text.splitn(3, ':');
    let port: u16 = parts
        .next()
        .and_then(|port| port.parse().ok())
        .ok_or("no port")?;
    let secret = parts.next().ok_or("no secret")?;
    let stop_on_entry = parts.next() == Some("entry");
    let stream =
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(|error| error.to_string())?;
    let _ = stream.set_nodelay(true);
    let input = stream.try_clone().map_err(|error| error.to_string())?;
    let session = Arc::new(Session {
        sender: Sender::new(stream),
        breakpoints: Mutex::default(),
        stopped: Mutex::new(None),
        pause: AtomicBool::new(false),
        stop_at_all_errors: AtomicBool::new(false),
        stop_at_uncaught_errors: AtomicBool::new(true),
        stop_on_entry,
        started: Mutex::new(false),
        start: Condvar::new(),
    });
    session.sender.event("hello", json!({ "secret": secret }));
    let _ = SESSION.set(session.clone());
    super::ENABLED.store(true, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("adesh-debugger".into())
        .spawn(move || {
            let mut input = BufReader::new(input);
            while let Ok(Some(request)) = protocol::read(&mut input) {
                session.take(request);
            }
            // Nobody can continue the program any more.
            std::process::exit(1);
        })
        .map_err(|error| error.to_string())?;
    Ok(())
}

pub(crate) fn current() -> Option<&'static Arc<Session>> {
    SESSION.get()
}

impl Session {
    pub fn breakpoints(&self) -> MutexGuard<'_, Breakpoints> {
        lock(&self.breakpoints)
    }

    fn take(&self, request: Json) {
        let arguments = &request["arguments"];
        let result = match request["command"].as_str().unwrap_or_default() {
            "setBreakpoints" => self.breakpoints().set(arguments),
            "setExceptionBreakpoints" => {
                let filters = arguments["filters"].as_array().cloned().unwrap_or_default();
                let has = |name: &str| filters.iter().any(|filter| filter == name);
                self.stop_at_all_errors.store(has("all"), Ordering::Relaxed);
                self.stop_at_uncaught_errors
                    .store(has("uncaught"), Ordering::Relaxed);
                Ok(Json::Null)
            }
            "pause" => {
                self.pause.store(true, Ordering::Relaxed);
                Ok(Json::Null)
            }
            "configurationDone" => {
                *lock(&self.started) = true;
                self.start.notify_all();
                Ok(Json::Null)
            }
            "threads" => Ok(json!({ "threads": [{ "id": 1, "name": "main" }] })),
            _ => {
                let stopped = lock(&self.stopped);
                match &*stopped {
                    Some(program) => {
                        let _ = program.send(request);
                        return;
                    }
                    None => Err("The program is running".to_string()),
                }
            }
        };
        self.sender.reply(&request, result);
    }

    /// Waits until the client has sent its breakpoints.
    pub fn wait_for_start(&self) {
        let mut started = lock(&self.started);
        while !*started {
            started = self
                .start
                .wait(started)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Serves requests until `serve` says that the program goes on.
    pub fn stop(&self, event: Json, mut serve: impl FnMut(&Json) -> Served) {
        let (program, requests) = mpsc::channel();
        *lock(&self.stopped) = Some(program);
        self.pause.store(false, Ordering::Relaxed);
        self.sender.event("stopped", event);
        while let Ok(request) = requests.recv() {
            match serve(&request) {
                Served::Reply(result) => self.sender.reply(&request, result),
                Served::Resume(body) => {
                    *lock(&self.stopped) = None;
                    self.sender.reply(&request, Ok(body));
                    break;
                }
            }
        }
        for request in requests.try_iter() {
            let running = "The program is running".to_string();
            self.sender.reply(&request, Err(running));
        }
    }
}

pub(crate) enum Served {
    Reply(Result<Json, String>),
    Resume(Json),
}

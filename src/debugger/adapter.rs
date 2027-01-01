//! `adesh debug-adapter`: what an editor starts to debug a program.

use super::protocol::{self, Sender};
use super::session::lock;
use serde_json::{Value as Json, json};
use std::io::{BufReader, Read};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const START_LIMIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(15);

struct Program {
    child: Arc<Mutex<Child>>,
    /// `None` if the program runs without the debugger.
    connection: Option<Sender>,
}

/// Serves one client on stdin and stdout until it leaves.
pub fn serve() -> i32 {
    let client = Arc::new(Sender::new(std::io::stdout()));
    let mut input = std::io::stdin().lock();
    let mut program: Option<Program> = None;
    let code = loop {
        let request = match protocol::read(&mut input) {
            Ok(Some(request)) => request,
            Ok(None) => break 0,
            Err(error) => {
                eprintln!("error: {error}");
                break 1;
            }
        };
        let arguments = &request["arguments"];
        match request["command"].as_str().unwrap_or_default() {
            "initialize" => client.reply(&request, Ok(capabilities())),
            "launch" if program.is_some() => {
                client.reply(&request, Err("A program is running already".into()));
            }
            "launch" => match launch(arguments, &client) {
                Ok(started) => {
                    client.reply(&request, Ok(Json::Null));
                    // Now breakpoints have somewhere to go.
                    client.event("initialized", json!({}));
                    watch(started.child.clone(), client.clone());
                    program = Some(started);
                }
                Err(text) => client.reply(&request, Err(text)),
            },
            "disconnect" => {
                client.reply(&request, Ok(Json::Null));
                break 0;
            }
            "terminate" => {
                if let Some(program) = &program {
                    let _ = lock(&program.child).kill();
                }
                client.reply(&request, Ok(Json::Null));
            }
            _ => match program.as_ref().map(|program| &program.connection) {
                Some(Some(connection)) => match try_forward(&program, connection, &request) {
                    Ok(()) => {}
                    // It can end while the client still sends its breakpoints.
                    Err(text) => client.reply(
                        &request,
                        match is_setup(&request) {
                            true => Ok(without_debugger(&request)),
                            false => Err(text),
                        },
                    ),
                },
                // Nothing can stop this program.
                Some(None) => client.reply(&request, Ok(without_debugger(&request))),
                None => client.reply(&request, Err("No program is running".into())),
            },
        }
    };
    if let Some(program) = program {
        let mut child = lock(&program.child);
        let _ = child.kill();
        let _ = child.wait();
    }
    code
}

fn try_forward(
    program: &Option<Program>,
    connection: &Sender,
    request: &Json,
) -> Result<(), String> {
    let has_ended = program
        .as_ref()
        .is_none_or(|program| !matches!(lock(&program.child).try_wait(), Ok(None)));
    if has_ended {
        return Err("The program has ended".into());
    }
    connection.send_as_is(request);
    Ok(())
}

fn is_setup(request: &Json) -> bool {
    let command = request["command"].as_str().unwrap_or_default();
    command.starts_with("set") || matches!(command, "configurationDone" | "threads")
}

fn without_debugger(request: &Json) -> Json {
    match request["command"].as_str().unwrap_or_default() {
        "threads" => json!({ "threads": [{ "id": 1, "name": "main" }] }),
        "setBreakpoints" => {
            let wanted = request["arguments"]["breakpoints"].as_array();
            let list: Vec<_> = wanted
                .into_iter()
                .flatten()
                .map(|_| json!({ "verified": false }))
                .collect();
            json!({ "breakpoints": list })
        }
        _ => Json::Null,
    }
}

fn capabilities() -> Json {
    json!({
        "supportsConfigurationDoneRequest": true,
        "supportsConditionalBreakpoints": true,
        "supportsHitConditionalBreakpoints": true,
        "supportsLogPoints": true,
        "supportsEvaluateForHovers": true,
        "supportsSetVariable": true,
        "supportsExceptionInfoRequest": true,
        "supportsTerminateRequest": true,
        "supportsVariableType": true,
        "exceptionBreakpointFilters": [
            {
                "filter": "uncaught",
                "label": "Uncaught Errors",
                "description": "Stop at an error that no `try` handles",
                "default": true,
            },
            {
                "filter": "all",
                "label": "All Errors",
                "description": "Stop at every error, even if the program handles it",
                "default": false,
            },
        ],
    })
}

fn launch(arguments: &Json, client: &Arc<Sender>) -> Result<Program, String> {
    let file = arguments["program"]
        .as_str()
        .filter(|file| !file.is_empty())
        .ok_or("`program` must name the file to run")?;
    let has_debugger = arguments["noDebug"] != true;
    let adesh = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = Command::new(adesh);
    // The interpreter is the engine that keeps what the debugger shows.
    command.args(["run", "--interpreter", "--quiet", "--no-color"]);
    command.arg(file);
    let list = arguments["args"].as_array().into_iter().flatten();
    let list: Vec<_> = list.filter_map(Json::as_str).collect();
    if !list.is_empty() {
        command.arg("--").args(list);
    }
    if let Some(folder) = arguments["cwd"].as_str() {
        command.current_dir(folder);
    }
    for (name, value) in arguments["env"].as_object().into_iter().flatten() {
        match value.as_str() {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let listener =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| error.to_string())?;
    let port = listener
        .local_addr()
        .map_err(|error| error.to_string())?
        .port();
    // Other programs on this computer can reach the port as well.
    let secret = uuid::Uuid::new_v4().simple().to_string();
    command.env_remove(super::VARIABLE);
    if has_debugger {
        let entry = match arguments["stopOnEntry"] == true {
            true => "entry",
            false => "",
        };
        command.env(super::VARIABLE, format!("{port}:{secret}:{entry}"));
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start the program: {error}"))?;
    client.event(
        "process",
        json!({ "name": file, "systemProcessId": child.id(), "startMethod": "launch" }),
    );
    if !has_debugger {
        return Ok(Program {
            child: Arc::new(Mutex::new(child)),
            connection: None,
        });
    }
    let (stream, mut input) = match accept(&listener, &secret, &mut child) {
        Ok(connection) => connection,
        Err(text) => {
            let _ = child.kill();
            let output = child.wait_with_output();
            let errors = output.map(|output| output.stderr).unwrap_or_default();
            return Err(format!("{text}\n{}", String::from_utf8_lossy(&errors)));
        }
    };
    let to_client = client.clone();
    std::thread::spawn(move || {
        while let Ok(Some(message)) = protocol::read(&mut input) {
            to_client.send(message);
        }
    });
    Ok(Program {
        child: Arc::new(Mutex::new(child)),
        connection: Some(Sender::new(stream)),
    })
}

type Connection = (TcpStream, BufReader<TcpStream>);

/// Waits for the program to connect, and checks that it is the program.
fn accept(listener: &TcpListener, secret: &str, child: &mut Child) -> Result<Connection, String> {
    let start = Instant::now();
    let text = |error: std::io::Error| error.to_string();
    listener.set_nonblocking(true).map_err(text)?;
    while start.elapsed() < START_LIMIT {
        if let Ok((stream, _)) = listener.accept() {
            stream.set_nonblocking(false).map_err(text)?;
            let _ = stream.set_nodelay(true);
            stream.set_read_timeout(Some(START_LIMIT)).map_err(text)?;
            let mut input = BufReader::new(stream.try_clone().map_err(text)?);
            let hello = protocol::read(&mut input);
            if matches!(&hello, Ok(Some(hello)) if hello["body"]["secret"] == secret) {
                stream.set_read_timeout(None).map_err(text)?;
                return Ok((stream, input));
            }
            continue;
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("The program ended before it started: {status}"));
        }
        std::thread::sleep(POLL);
    }
    Err("The program did not connect to the debugger".into())
}

/// Passes the output of the program on, and tells the client when it ends.
fn watch(child: Arc<Mutex<Child>>, client: Arc<Sender>) {
    let (done, both_done) = mpsc::channel();
    {
        let mut child = lock(&child);
        if let Some(output) = child.stdout.take() {
            pump(output, "stdout", client.clone(), done.clone());
        }
        if let Some(output) = child.stderr.take() {
            pump(output, "stderr", client.clone(), done);
        }
    }
    std::thread::spawn(move || {
        let status = loop {
            let status = lock(&child).try_wait();
            match status {
                Ok(None) => std::thread::sleep(POLL),
                Ok(Some(status)) => break status.code(),
                Err(_) => break None,
            }
        };
        // A program that this one started can keep the output open.
        for _ in 0..2 {
            let _ = both_done.recv_timeout(Duration::from_secs(1));
        }
        client.event("exited", json!({ "exitCode": status.unwrap_or(-1) }));
        client.event("terminated", json!({}));
    });
}

fn pump(
    mut output: impl Read + Send + 'static,
    category: &'static str,
    client: Arc<Sender>,
    done: mpsc::Sender<()>,
) {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        while let Ok(count @ 1..) = output.read(&mut buffer) {
            bytes.extend_from_slice(&buffer[..count]);
            let text = take_text(&mut bytes);
            if !text.is_empty() {
                client.event("output", json!({ "category": category, "output": text }));
            }
        }
        if !bytes.is_empty() {
            let text = String::from_utf8_lossy(&bytes);
            client.event("output", json!({ "category": category, "output": text }));
        }
        let _ = done.send(());
    });
}

/// Takes the text at the start of `bytes`, but not half of a character.
fn take_text(bytes: &mut Vec<u8>) -> String {
    let end = match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => bytes.len(),
    };
    String::from_utf8_lossy(&bytes.drain(..end).collect::<Vec<_>>()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::take_text;

    #[test]
    fn keeps_half_a_character_for_later() {
        let mut bytes = "aé".as_bytes()[..2].to_vec();
        assert_eq!(take_text(&mut bytes), "a");
        bytes.push("é".as_bytes()[1]);
        assert_eq!(take_text(&mut bytes), "é");
        assert!(bytes.is_empty());
    }
}

//! Debugs programs the way an editor does: over stdin and stdout of
//! `adesh debug-adapter`.

use serde_json::{Value as Json, json};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(60);

struct Client {
    adapter: Child,
    input: ChildStdin,
    messages: mpsc::Receiver<Json>,
    /// Events that came while something else was awaited.
    events: Vec<Json>,
    output: String,
    number: u64,
    folder: tempfile::TempDir,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.adapter.kill();
        let _ = self.adapter.wait();
    }
}

fn read(input: &mut impl BufRead) -> Option<Json> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        match line.trim().split_once(": ") {
            Some((_, value)) => length = value.parse().unwrap(),
            None => break,
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body).ok()?;
    Some(serde_json::from_slice(&body).unwrap())
}

impl Client {
    /// Starts to debug `main.adesh`, the first of `files`, and waits until it
    /// takes breakpoints.
    fn launch(files: &[(&str, &str)], more: Json) -> Self {
        let folder = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(folder.path().join(name), text).unwrap();
        }
        let mut adapter = Command::new(env!("CARGO_BIN_EXE_adesh"))
            .arg("debug-adapter")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, messages) = mpsc::channel();
        let mut output = BufReader::new(adapter.stdout.take().unwrap());
        std::thread::spawn(move || {
            while let Some(message) = read(&mut output) {
                let _ = sender.send(message);
            }
        });
        let mut client = Self {
            input: adapter.stdin.take().unwrap(),
            adapter,
            messages,
            events: Vec::new(),
            output: String::new(),
            number: 0,
            folder,
        };
        let able = client.ok("initialize", json!({ "adapterID": "adesh" }));
        assert_eq!(able["supportsConditionalBreakpoints"], true);
        let mut arguments = json!({ "program": client.path(files[0].0) });
        for (name, value) in more.as_object().into_iter().flatten() {
            arguments[name] = value.clone();
        }
        client.ok("launch", arguments);
        client.event("initialized");
        client
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().canonicalize().unwrap().join(name)
    }

    fn next(&mut self) -> Json {
        let message = self.messages.recv_timeout(LIMIT).expect("a message");
        let is_output = message["event"] == "output" && message["body"]["category"] != "stderr";
        if is_output {
            self.output += message["body"]["output"].as_str().unwrap();
        }
        message
    }

    fn ask(&mut self, command: &str, arguments: Json) -> Result<Json, String> {
        self.number += 1;
        let number = self.number;
        let text =
            json!({ "seq": number, "type": "request", "command": command, "arguments": arguments })
                .to_string();
        write!(self.input, "Content-Length: {}\r\n\r\n{text}", text.len()).unwrap();
        self.input.flush().unwrap();
        loop {
            let message = self.next();
            if message["type"] == "event" {
                self.events.push(message);
            } else if message["request_seq"] == number {
                return if message["success"] == true {
                    Ok(message["body"].clone())
                } else {
                    Err(message["message"].as_str().unwrap().to_string())
                };
            }
        }
    }

    fn ok(&mut self, command: &str, arguments: Json) -> Json {
        self.ask(command, arguments)
            .unwrap_or_else(|error| panic!("{command}: {error}"))
    }

    fn event(&mut self, name: &str) -> Json {
        loop {
            let at = self.events.iter().position(|event| event["event"] == name);
            if let Some(at) = at {
                return self.events.remove(at)["body"].clone();
            }
            let message = self.next();
            assert!(
                name == "terminated" || message["event"] != "terminated",
                "ended before `{name}`; output: {}",
                self.output
            );
            self.events.push(message);
        }
    }

    fn break_at(&mut self, name: &str, breakpoints: Json) -> Json {
        let source = json!({ "path": self.path(name) });
        let arguments = json!({ "source": source, "breakpoints": breakpoints });
        self.ok("setBreakpoints", arguments)["breakpoints"].clone()
    }

    fn start(&mut self) {
        self.ok("configurationDone", json!({}));
    }

    /// Waits for a stop. Gives the reason and `function:line` of each frame.
    fn stopped(&mut self) -> (String, Vec<String>) {
        let event = self.event("stopped");
        let reason = event["reason"].as_str().unwrap().to_string();
        let stack = self.ok("stackTrace", json!({ "threadId": 1 }));
        let frames = stack["stackFrames"].as_array().unwrap().iter();
        let frames = frames
            .map(|frame| format!("{}:{}", frame["name"].as_str().unwrap(), frame["line"]))
            .collect();
        (reason, frames)
    }

    fn step(&mut self, command: &str) -> Vec<String> {
        self.ok(command, json!({ "threadId": 1 }));
        self.stopped().1
    }

    fn expect_end(&mut self, command: &str) -> i64 {
        self.ok(command, json!({ "threadId": 1 }));
        let code = self.event("exited")["exitCode"].as_i64().unwrap();
        self.event("terminated");
        code
    }

    fn frame(&mut self, index: usize) -> Json {
        let stack = self.ok("stackTrace", json!({ "threadId": 1 }));
        stack["stackFrames"][index].clone()
    }

    fn scope(&mut self, frame: usize, name: &str) -> Json {
        let id = self.frame(frame)["id"].clone();
        let scopes = self.ok("scopes", json!({ "frameId": id }));
        let scopes = scopes["scopes"].as_array().unwrap();
        let scope = scopes.iter().find(|scope| scope["name"] == name);
        scope.unwrap_or_else(|| panic!("no {name}"))["variablesReference"].clone()
    }

    fn open(&mut self, reference: &Json) -> Vec<Json> {
        let answer = self.ok("variables", json!({ "variablesReference": reference }));
        answer["variables"].as_array().unwrap().clone()
    }

    /// `name = value` for each variable of a scope.
    fn variables(&mut self, frame: usize, scope: &str) -> Vec<String> {
        let scope = self.scope(frame, scope);
        show(&self.open(&scope))
    }

    fn evaluate(&mut self, text: &str) -> Result<String, String> {
        self.ask(
            "evaluate",
            json!({ "expression": text, "context": "watch" }),
        )
        .map(|answer| answer["result"].as_str().unwrap().to_string())
    }
}

fn show(variables: &[Json]) -> Vec<String> {
    let text = |value: &Json| value.as_str().unwrap().to_string();
    variables
        .iter()
        .map(|variable| format!("{} = {}", text(&variable["name"]), text(&variable["value"])))
        .collect()
}

const PROGRAM: &str = r#"class Account {
    let owner: string;
    let balance: i32;

    constructor(owner: string, balance: i32) {
        this.owner = owner;
        this.balance = balance;
    }

    fn deposit(amount: i32) {
        let before = this.balance;
        this.balance = before + amount;
        return this.balance;
    }
}

fn total(values: i32[]) -> i32 {
    let sum = 0;
    for value in values {
        let half = value / 2;
        sum = sum + value;
    }
    return sum;
}

let limit = 100;

fn main() {
    let account = new Account("Mira", 10);
    let values = [1, 2, 3, 4];
    account.deposit(5);
    let all = total(values);
    print("total", all);
    let doubled = values.map((value) => {
        let twice = value * 2;
        return twice;
    });
    print("last", doubled[3]);
}
"#;

#[test]
fn breakpoints_stack_and_variables() {
    let mut client = Client::launch(&[("main.adesh", PROGRAM)], Json::Null);
    client.break_at("main.adesh", json!([{ "line": 20 }, { "line": 9 }]));
    client.start();

    // The empty line has no statement: the next one is in `deposit`.
    let (reason, frames) = client.stopped();
    assert_eq!(reason, "breakpoint");
    assert_eq!(frames, ["Account.deposit:11", "main:31"]);
    let this = client.scope(0, "Local");
    let variables = client.open(&this);
    assert_eq!(
        show(&variables),
        [
            "amount = 5",
            "this = Account {owner: \"Mira\", balance: 10}"
        ]
    );
    let fields = client.open(&variables[1]["variablesReference"]);
    assert_eq!(show(&fields), ["owner = \"Mira\"", "balance = 10"]);
    assert_eq!(fields[1]["evaluateName"], "this.balance");

    client.ok("continue", json!({}));
    assert_eq!(client.stopped().1, ["total:20", "main:32"]);
    assert_eq!(
        client.variables(0, "Local"),
        ["values = [1, 2, 3, 4]", "sum = 0", "value = 1"]
    );
    // The variables and the code of the caller.
    assert!(
        client
            .variables(1, "Local")
            .contains(&"values = [1, 2, 3, 4]".to_string())
    );
    let module = client.variables(0, "Module");
    assert_eq!(module[0], "limit = 100");
    assert!(!module.iter().any(|variable| variable.starts_with("print")));

    // A loop stops at the same line again.
    client.ok("continue", json!({}));
    client.stopped();
    assert_eq!(client.evaluate("sum + value * 10").unwrap(), "21");
    assert_eq!(client.evaluate("total([1, 2]) + 1").unwrap(), "4");
    assert!(client.evaluate("nothing").unwrap_err().contains("nothing"));
    assert!(client.evaluate("1 +").is_err());

    client.break_at("main.adesh", json!([]));
    assert_eq!(client.expect_end("continue"), 0);
    assert_eq!(client.output, "total 10\nlast 8\n");
}

#[test]
fn steps() {
    let options = json!({ "stopOnEntry": true });
    let mut client = Client::launch(&[("main.adesh", PROGRAM)], options);
    client.start();
    assert_eq!(
        client.stopped(),
        ("entry".into(), vec!["(module):26".into()])
    );
    assert_eq!(client.step("next"), ["main:29"]);
    assert_eq!(client.step("stepIn"), ["Account.constructor:6", "main:29"]);
    assert_eq!(client.step("stepOut"), ["main:30"]);
    assert_eq!(client.step("next"), ["main:31"]);
    assert_eq!(client.step("stepIn"), ["Account.deposit:11", "main:31"]);
    assert_eq!(client.step("next"), ["Account.deposit:12", "main:31"]);
    assert_eq!(client.step("next"), ["Account.deposit:13", "main:31"]);
    assert_eq!(client.step("next"), ["main:32"]);
    assert_eq!(client.step("stepIn"), ["total:18", "main:32"]);
    assert_eq!(client.step("next"), ["total:19", "main:32"]);
    assert_eq!(client.step("next"), ["total:20", "main:32"]);
    assert_eq!(client.step("next"), ["total:21", "main:32"]);
    assert_eq!(client.step("next"), ["total:20", "main:32"]);
    assert_eq!(client.step("stepOut"), ["main:33"]);
    assert_eq!(client.step("next"), ["main:34"]);
    // Output appears at once, not at the end.
    assert_eq!(client.output, "total 10\n");
    assert_eq!(client.step("stepIn"), ["(function):35", "main:34"]);
    assert_eq!(client.variables(0, "Local"), ["value = 1"]);
    // Out of this call, past those for the other elements.
    assert_eq!(client.step("stepOut"), ["main:38"]);
    client.ok("disconnect", json!({}));
}

#[test]
fn conditions_counts_and_messages() {
    let mut client = Client::launch(&[("main.adesh", PROGRAM)], Json::Null);
    let set = client.break_at(
        "main.adesh",
        json!([
            { "line": 20, "condition": "value % 2 == 0", "hitCondition": "2" },
            { "line": 21, "logMessage": "sum {sum} half {half}" },
            { "line": 23, "hitCondition": "often" },
        ]),
    );
    assert!(set[2]["message"].as_str().unwrap().contains("hit count"));
    client.start();
    client.stopped();
    assert_eq!(client.evaluate("value").unwrap(), "4");
    assert_eq!(client.output, "sum 0 half 0\nsum 1 half 1\nsum 3 half 1\n");
    client.expect_end("continue");
}

#[test]
fn changes_values() {
    let source = "fn main() {\n    let count = 1;\n    let list = [1, 2];\n    let who = { name: \"a\" };\n    print(count, list[1], who.name);\n}\n";
    let mut client = Client::launch(&[("main.adesh", source)], Json::Null);
    client.break_at("main.adesh", json!([{ "line": 5 }]));
    client.start();
    client.stopped();
    let locals = client.scope(0, "Local");
    let variables = client.open(&locals);
    let mut set = |reference: &Json, name: &str, value: &str| {
        client.ask(
            "setVariable",
            json!({ "variablesReference": reference, "name": name, "value": value }),
        )
    };
    assert_eq!(set(&locals, "count", "40 + 2").unwrap()["value"], "42");
    let list = &variables[1]["variablesReference"];
    assert_eq!(set(list, "[1]", "7").unwrap()["value"], "7");
    let who = &variables[2]["variablesReference"];
    assert_eq!(set(who, "name", "\"b\"").unwrap()["value"], "\"b\"");
    assert!(set(&locals, "count", "1); print(1").is_err());
    assert!(set(&locals, "absent", "1").is_err());
    // A pointer that rests on a call must not run it.
    let hover = json!({ "expression": "print(1)", "context": "hover" });
    assert!(client.ask("evaluate", hover).is_err());
    assert_eq!(client.expect_end("continue"), 0);
    assert_eq!(client.output, "42 7 b\n");
}

const ERRORS: &str = r#"fn risky(n: i32) {
    if n > 1 {
        throw "too big";
    }
    return n;
}

fn main() {
    try {
        risky(2);
    } catch (error) {
        print("handled", error);
    }
    risky(3);
}
"#;

#[test]
fn stops_at_uncaught_errors() {
    let mut client = Client::launch(&[("main.adesh", ERRORS)], Json::Null);
    client.ok(
        "setExceptionBreakpoints",
        json!({ "filters": ["uncaught"] }),
    );
    client.start();
    let (reason, frames) = client.stopped();
    assert_eq!(reason, "exception");
    assert_eq!(frames, ["risky:3", "main:14"]);
    assert_eq!(client.evaluate("n").unwrap(), "3");
    let info = client.ok("exceptionInfo", json!({ "threadId": 1 }));
    assert!(info["description"].as_str().unwrap().contains("too big"));
    assert_ne!(client.expect_end("continue"), 0);
    assert!(client.output.starts_with("handled too big\n"));
}

#[test]
fn stops_at_all_errors_once() {
    let mut client = Client::launch(&[("main.adesh", ERRORS)], Json::Null);
    client.ok(
        "setExceptionBreakpoints",
        json!({ "filters": ["all", "uncaught"] }),
    );
    client.start();
    assert_eq!(client.stopped().1, ["risky:3", "main:10"]);
    client.ok("continue", json!({}));
    assert_eq!(client.stopped().1, ["risky:3", "main:14"]);
    client.expect_end("continue");
}

#[test]
fn imported_files() {
    let main = "import { area } from \"./shapes.adesh\";\nimport { sqrt } from \"Math\";\nfn main() {\n    let side = sqrt(16);\n    print(area(side));\n}\n";
    let shapes = "export fn area(side) {\n    let result = side * side;\n    return result;\n}\n";
    let files = [("main.adesh", main), ("shapes.adesh", shapes)];
    let mut client = Client::launch(&files, json!({ "stopOnEntry": true }));
    client.break_at("shapes.adesh", json!([{ "line": 3 }]));
    client.start();
    client.stopped();
    client.ok("continue", json!({}));
    assert_eq!(client.stopped().1, ["area:3", "main:5"]);
    let source = client.frame(0)["source"]["path"].clone();
    assert_eq!(source, json!(client.path("shapes.adesh")));
    assert_eq!(
        client.variables(0, "Local"),
        ["side = 4.0", "result = 16.0"]
    );
    client.expect_end("continue");
}

#[test]
fn pauses_and_takes_breakpoints_while_running() {
    let source = "fn main() {\n    let n = 0;\n    while true {\n        n = n + 1;\n    }\n}\n";
    let mut client = Client::launch(&[("main.adesh", source)], Json::Null);
    client.start();
    assert!(client.ask("scopes", json!({ "frameId": 1 })).is_err());
    client.ok("pause", json!({ "threadId": 1 }));
    assert_eq!(client.stopped().0, "pause");
    client.ok("continue", json!({}));
    client.break_at("main.adesh", json!([{ "line": 4 }]));
    assert_eq!(
        client.stopped(),
        ("breakpoint".into(), vec!["main:4".into()])
    );
    client.break_at("main.adesh", json!([]));
    client.ok("continue", json!({}));
    client.ok("terminate", json!({}));
    client.event("terminated");
}

#[test]
fn recursion_keeps_every_call() {
    let source = "fn fib(n) {\n    if n < 2 {\n        return n;\n    }\n    return fib(n - 1) + fib(n - 2);\n}\nfn down(n) {\n    if n == 0 {\n        return 7;\n    }\n    return down(n - 1);\n}\nprint(fib(3), down(3));\nprint(down(100000));\n";
    let mut client = Client::launch(&[("main.adesh", source)], Json::Null);
    client.break_at(
        "main.adesh",
        json!([{ "line": 3 }, { "line": 9, "hitCondition": "1" }]),
    );
    client.start();
    assert_eq!(
        client.stopped().1,
        ["fib:3", "fib:5", "fib:5", "(module):13"]
    );
    client.break_at("main.adesh", json!([{ "line": 9, "hitCondition": "1" }]));
    client.ok("continue", json!({}));
    assert_eq!(client.stopped().1.len(), 5);
    // A tail call this deep still needs no more stack than without a debugger.
    assert_eq!(client.expect_end("continue"), 0);
    assert_eq!(client.output, "2 7\n7\n");
}

#[test]
fn programs_that_do_not_compile_and_runs_without_debugger() {
    let mut client = Client::launch(&[("main.adesh", "let x: i32 = \"a\";\n")], Json::Null);
    client.start();
    assert_ne!(client.event("exited")["exitCode"], 0);
    client.event("terminated");
    let has_error = |event: &Json| {
        event["body"]["output"]
            .as_str()
            .is_some_and(|text| text.contains("i32"))
    };
    assert!(client.events.iter().any(has_error), "{:?}", client.events);

    let options = json!({ "noDebug": true, "args": ["x"], "env": { "GREETING": "hi" } });
    let mut client = Client::launch(&[("main.adesh", PROGRAM)], options);
    client.break_at("main.adesh", json!([{ "line": 20 }]));
    client.start();
    assert_eq!(client.event("exited")["exitCode"], 0);
    assert_eq!(client.output, "total 10\nlast 8\n");
}

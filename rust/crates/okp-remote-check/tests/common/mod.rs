//! The program as a test of an app starts it.
#![allow(dead_code)]
use okp_remote_check::phone::{Answer, Phone};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

pub struct Program {
    child: Child,
    input: ChildStdin,
    lines: Receiver<Value>,
}

impl Program {
    pub fn start(arguments: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_okp-remote-check"))
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let line = serde_json::from_str(&line).expect("every line is JSON");
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            input: child.stdin.take().unwrap(),
            child,
            lines,
        }
    }

    pub fn write(&mut self, line: &Value) {
        writeln!(self.input, "{line}").unwrap();
    }

    pub fn next(&self) -> Value {
        self.lines.recv_timeout(WAIT).expect("the program answers")
    }

    /// One question to the phone.
    pub fn run(&mut self, line: Value) -> Value {
        self.write(&line);
        self.next()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Player {
    pub program: Program,
    pub port: u16,
    pub id: String,
    pub fingerprint: String,
    /// Every report so far.
    pub events: Vec<Value>,
    /// Connections before the last command, which can end after it.
    before: u64,
}

impl Player {
    pub fn start(settings: Value) -> Self {
        Self::with(&["--set", &settings.to_string()])
    }

    pub fn with(arguments: &[&str]) -> Self {
        let program = Program::start(&[&["player"], arguments].concat());
        let first = program.next();
        assert_eq!(first["event"], "listening");
        Self {
            program,
            port: first["port"].as_u64().unwrap().try_into().unwrap(),
            id: first["id"].as_str().unwrap().into(),
            fingerprint: first["fingerprint"].as_str().unwrap().into(),
            events: Vec::new(),
            before: 0,
        }
    }

    pub fn address(&self) -> SocketAddr {
        (Ipv4Addr::LOCALHOST, self.port).into()
    }

    pub fn phone(&self) -> Phone {
        Phone::new(self.address())
    }

    /// The first report from now on, or already here, that `wanted` accepts.
    pub fn event(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        let mut at = 0;
        let end = Instant::now() + WAIT;
        loop {
            while at < self.events.len() {
                if wanted(&self.events[at]) {
                    return self.events[at].clone();
                }
                at += 1;
            }
            assert!(Instant::now() < end, "not reported in {:#?}", self.events);
            self.events.push(self.program.next());
        }
    }

    /// Forgets the reports so far and sends a command.
    pub fn control(&mut self, command: Value) -> Value {
        self.program.write(&command);
        let done = self.event(|event| event["event"] == "done" || event["event"] == "error");
        self.events.clear();
        self.before = done["connections"].as_u64().unwrap_or(self.before);
        done
    }

    pub fn set(&mut self, settings: Value) {
        assert_eq!(self.control(json!({"set":settings}))["event"], "done");
    }

    pub fn code(&mut self, asked: &Answer) -> String {
        let id = asked.json["pairing_id"].clone();
        let shown = self.event(|event| event["event"] == "screen" && event["pairing_id"] == id);
        shown["code"].as_str().unwrap().to_owned()
    }

    pub fn pair(&mut self, phone: &mut Phone) {
        phone.pair_with("Phone", |asked| self.code(asked)).unwrap();
        assert_eq!(phone.version(), Some(2));
    }

    pub fn paired(&mut self) -> Phone {
        let mut phone = self.phone();
        self.pair(&mut phone);
        self.events.clear();
        phone
    }

    /// The end of the connection that `wanted` accepts.
    pub fn connection(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        let before = self.before;
        self.event(|event| {
            event["event"] == "connection"
                && event["number"].as_u64().unwrap() > before
                && wanted(event)
        })
    }

    /// The paths asked for so far. Call it after the phone has its reply.
    pub fn paths(&mut self) -> Vec<String> {
        // What is reported before the answer to this has happened before it.
        self.program.write(&json!({"set":{}}));
        loop {
            let event = self.program.next();
            if event["event"] == "done" {
                break;
            }
            self.events.push(event);
        }
        let requests = self
            .events
            .iter()
            .filter(|event| event["event"] == "request");
        requests
            .map(|event| event["target"].as_str().unwrap().to_owned())
            .collect()
    }
}

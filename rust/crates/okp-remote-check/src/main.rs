use okp_remote_check::phone::{Driver, Phone};
use okp_remote_check::player::{Options, Player, Settings};
use serde_json::Value;
use std::io::{BufRead, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;

const HELP: &str = include_str!("help.txt");

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let done = match arguments.next().as_deref() {
        Some("player") => player(arguments),
        Some("phone") => phone(arguments),
        Some("help" | "--help" | "-h") => {
            print!("{HELP}");
            Ok(())
        }
        _ => Err("say player or phone, or --help".to_owned()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("okp-remote-check: {message}");
            ExitCode::from(2)
        }
    }
}

/// One JSON object to a line. Whoever started this program is gone when nobody
/// reads them, and it must not stay behind.
fn print(value: &Value) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{value}").and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

fn player(mut arguments: impl Iterator<Item = String>) -> Result<(), String> {
    let mut options = Options::default();
    let mut settings = Settings::default();
    let mut exit_with_stdin = false;
    while let Some(argument) = arguments.next() {
        if argument == "--exit-with-stdin" {
            exit_with_stdin = true;
            continue;
        }
        let value = arguments
            .next()
            .ok_or(format!("{argument} is unknown or needs a value"))?;
        let bad = |error: &dyn std::fmt::Display| format!("{argument}: {error}");
        match argument.as_str() {
            "--port" => options.port = value.parse().map_err(|error| bad(&error))?,
            "--bind" => options.bind = value.parse().map_err(|error| bad(&error))?,
            "--name" => options.name = value,
            "--platform" => options.platform = value,
            "--id" => options.id = Some(value),
            "--keep" => options.keep = Some(value.into()),
            "--code" => settings.code = Some(value),
            "--set" => {
                let changes = serde_json::from_str(&value).map_err(|error| bad(&error))?;
                settings.change(&changes)?;
            }
            _ => return Err(format!("{argument} is unknown")),
        }
    }
    options.settings = settings;
    let player =
        Player::start(options, |event| print(&event)).map_err(|error| error.to_string())?;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if !line.trim().is_empty() {
            player.control(&line);
        }
    }
    if exit_with_stdin {
        return Ok(());
    }
    loop {
        std::thread::park();
    }
}

fn phone(mut arguments: impl Iterator<Item = String>) -> Result<(), String> {
    let mut address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let mut keep = None;
    while let Some(argument) = arguments.next() {
        let value = arguments
            .next()
            .ok_or(format!("{argument} is unknown or needs a value"))?;
        let bad = |error: &dyn std::fmt::Display| format!("{argument}: {error}");
        match argument.as_str() {
            "--port" => address.set_port(value.parse().map_err(|error| bad(&error))?),
            "--host" => address.set_ip(value.parse().map_err(|error| bad(&error))?),
            "--keep" => keep = Some(value.into()),
            _ => return Err(format!("{argument} is unknown")),
        }
    }
    let phone = match keep {
        Some(file) => Phone::open(address, file).map_err(|error| error.to_string())?,
        None => Phone::new(address),
    };
    let mut driver = Driver::new(phone);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if !line.trim().is_empty() {
            print(&driver.run(&line));
        }
    }
    Ok(())
}

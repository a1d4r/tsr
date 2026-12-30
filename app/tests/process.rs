//! The program itself: what it exits with, and how it starts and stops.

use std::net::TcpListener;
use std::process::{Command, Output};

fn tsr() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tsr"));
    // Whoever runs the tests may have settings of their own.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("TSR_") {
            command.env_remove(name);
        }
    }
    command
}

fn code(output: &Output) -> Option<i32> {
    output.status.code()
}

#[test]
fn mistakes_and_failures_are_told_apart() {
    let version = tsr().arg("--version").output().unwrap();
    assert_eq!(code(&version), Some(0));
    let expected = format!("tsr {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(String::from_utf8(version.stdout).unwrap(), expected);
    let wrong = tsr().env("TSR_CACHE", "1").output().unwrap();
    assert_eq!(code(&wrong), Some(2));
    assert!(
        String::from_utf8(wrong.stderr)
            .unwrap()
            .contains("TSR_CACHE")
    );
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap().to_string();
    let failed = tsr().args(["--listen", &address]).output().unwrap();
    assert_eq!(code(&failed), Some(1));
}

#[cfg(unix)]
#[test]
fn it_serves_until_it_is_told_to_stop() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let directory = std::env::temp_dir().join(format!("tsr-process-{}", std::process::id()));
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut server = tsr()
        .env("TSR_DIR", &directory)
        .env("TSR_LISTEN", port.to_string())
        .arg("--allow-loopback")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    let mut log = BufReader::new(server.stderr.take().unwrap());
    log.read_line(&mut said).unwrap();
    assert!(said.contains(&format!("serves http://{port}")), "{said}");
    let mut client = TcpStream::connect(port).unwrap();
    client.write_all(b"GET /readyz HTTP/1.0\r\n\r\n").unwrap();
    let mut answer = String::new();
    client.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    Command::new("kill")
        .arg(server.id().to_string())
        .status()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        match server.try_wait().unwrap() {
            Some(status) => break status,
            None if start.elapsed() > Duration::from_secs(5) => {
                server.kill().unwrap();
                panic!("it goes on");
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    assert!(status.success());
    assert!(directory.is_dir());
    std::fs::remove_dir_all(directory).unwrap();
}

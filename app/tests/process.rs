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
    #[cfg(target_os = "linux")]
    {
        // There is no room for the log.
        let full = std::fs::File::options().write(true).open("/dev/full");
        let wrong = tsr().arg("--nope").stderr(full.unwrap()).status().unwrap();
        assert_eq!(wrong.code(), Some(2));
    }
}

#[test]
fn it_says_what_is_amiss() {
    let output = tsr()
        .env("TSR_CAHCE", "1")
        .env("TSR_CONFIG", "/no/config")
        .env("TSR_LISTEN", "127.0.0.1:0")
        .env("TSR_LISTEN_TLS", "127.0.0.1:0")
        .env("TSR_CERT", "/no/cert")
        .env("TSR_KEY", "/no/key")
        .output()
        .unwrap();
    assert_eq!(code(&output), Some(1));
    let said = String::from_utf8(output.stderr).unwrap();
    for part in [
        "TSR_CAHCE is not a setting",
        "/no/config is not there",
        "cert and key: /no/cert: ",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
}

#[cfg(unix)]
#[test]
fn it_serves_until_it_is_told_to_stop() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::path::Path;
    use std::process::{Child, Stdio};
    use std::time::{Duration, Instant};
    /// Else it would outlive a test that has failed.
    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    let directory = std::env::temp_dir().join(format!("tsr-process-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let link = "abababababababababababababababababababab.torrent";
    let samples = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/0.4.0");
    std::fs::copy(Path::new(samples).join(link), directory.join(link)).unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let server = tsr()
        .env("TSR_DIR", &directory)
        .env("TSR_LISTEN", port.to_string())
        .arg("--allow-loopback")
        .stderr(Stdio::piped())
        .spawn();
    let mut server = Running(server.unwrap());
    let mut said = String::new();
    let mut log = BufReader::new(server.0.stderr.take().unwrap());
    log.read_line(&mut said).unwrap();
    assert!(said.contains(&format!("serves http://{port}")), "{said}");
    let ask = |request: &str| {
        let mut client = TcpStream::connect(port).unwrap();
        client.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        answer
    };
    ask("GET /readyz HTTP/1.0\r\n\r\n");
    // It goes on with what it was at before.
    let list = "POST /torrents HTTP/1.0\r\nContent-Length: 17\r\n\r\n{\"action\":\"list\"}";
    let start = Instant::now();
    while !ask(list).contains("\"stat\":1,") {
        assert!(start.elapsed() < Duration::from_secs(5), "{}", ask(list));
        std::thread::sleep(Duration::from_millis(10));
    }
    Command::new("kill")
        .arg(server.0.id().to_string())
        .status()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        match server.0.try_wait().unwrap() {
            Some(status) => break status,
            None if start.elapsed() > Duration::from_secs(10) => panic!("it goes on"),
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    assert!(status.success());
    std::fs::remove_dir_all(directory).unwrap();
}

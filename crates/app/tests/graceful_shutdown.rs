#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn run_signal_test(signal_flag: &str, signal_name: &str) {
    let bin_path = env!("CARGO_BIN_EXE_whatsapp-digest");
    let temp_dir = tempfile::tempdir().expect("create temp dir");

    // Bind to port 0 to let OS assign an unused ephemeral port
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);

    let mut child = Command::new(bin_path)
        .arg("--server")
        .arg("--port")
        .arg(port.to_string())
        .arg("--data-dir")
        .arg(temp_dir.path())
        .arg("--allow-unauthenticated")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn whatsapp-digest");

    let stdout = child.stdout.take().expect("child stdout");
    let stderr = child.stderr.take().expect("child stderr");

    let stderr_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut lines = Vec::new();
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            lines.push(line.clone());
            line.clear();
        }
        lines.join("")
    });

    let mut reader = BufReader::new(stdout);
    let mut server_ready = false;
    let mut captured_stdout = Vec::new();
    let mut line = String::new();
    let start = Instant::now();

    while start.elapsed() < Duration::from_secs(10) {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        captured_stdout.push(line.clone());
        if line.contains("listening on http://") {
            server_ready = true;
            break;
        }
    }

    assert!(
        server_ready,
        "Server failed to reach listening state within 10s. Logs: {:?}",
        captured_stdout
    );

    // Send the requested POSIX signal using standard kill
    let pid = child.id().to_string();
    let kill_status = Command::new("kill")
        .arg(signal_flag)
        .arg(&pid)
        .status()
        .expect("execute kill command");
    assert!(
        kill_status.success(),
        "Failed to send {signal_name} to pid {pid}"
    );

    // Wait for the child process to exit cleanly within 5 seconds
    let wait_start = Instant::now();
    let exit_status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if wait_start.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            panic!("Child process did not exit within 5s after receiving {signal_name}");
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    assert!(
        exit_status.success(),
        "Child process exited with failure status {exit_status:?} after {signal_name}"
    );

    // Drain remaining stdout produced during shutdown
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        captured_stdout.push(line.clone());
        line.clear();
    }

    let captured_stderr = stderr_thread.join().unwrap_or_default();
    let all_logs = format!("{}\n{}", captured_stdout.join(""), captured_stderr);
    assert!(
        all_logs.contains(signal_name)
            || all_logs.contains("All background tasks shut down cleanly"),
        "Logs did not contain shutdown confirmation for {signal_name}. Full logs:\n{all_logs}"
    );
}

#[test]
fn test_graceful_shutdown_on_sigterm() {
    run_signal_test("-TERM", "SIGTERM");
}

#[test]
fn test_graceful_shutdown_on_sigint() {
    run_signal_test("-INT", "SIGINT");
}

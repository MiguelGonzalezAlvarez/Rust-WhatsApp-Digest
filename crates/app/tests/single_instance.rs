#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn test_single_instance_second_launch_clean_exit() {
    let bin_path = env!("CARGO_BIN_EXE_whatsapp-digest");
    let temp_dir_1 = tempfile::tempdir().expect("create temp dir 1");
    let temp_dir_2 = tempfile::tempdir().expect("create temp dir 2");

    // Bind to port 0 to let OS assign an unused ephemeral port
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);

    // Spawn first instance in desktop mode (without --server)
    let mut primary = Command::new(bin_path)
        .arg("--port")
        .arg(port.to_string())
        .arg("--data-dir")
        .arg(temp_dir_1.path())
        .arg("--no-browser")
        .arg("--no-tray")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn primary whatsapp-digest");

    let primary_stdout = primary.stdout.take().expect("primary stdout");
    let mut reader = BufReader::new(primary_stdout);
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
        "Primary instance failed to reach listening state within 10s. Logs:\n{}",
        captured_stdout.join("")
    );

    // Now launch second instance with same port in desktop mode
    let second_output = Command::new(bin_path)
        .arg("--port")
        .arg(port.to_string())
        .arg("--data-dir")
        .arg(temp_dir_2.path())
        .arg("--no-browser")
        .arg("--no-tray")
        .output()
        .expect("execute second whatsapp-digest instance");

    let combined_second_logs = format!(
        "{}\n{}",
        String::from_utf8_lossy(&second_output.stdout),
        String::from_utf8_lossy(&second_output.stderr)
    );

    // Primary cleanup
    let _ = primary.kill();
    let _ = primary.wait();

    assert!(
        second_output.status.success(),
        "Second instance was expected to exit cleanly with code 0, but exited with: {:?}. Logs:\n{}",
        second_output.status,
        combined_second_logs
    );

    assert!(
        combined_second_logs.contains("already running on port"),
        "Second instance logs should mention that an instance is already running. Logs:\n{}",
        combined_second_logs
    );
}

#[test]
fn test_single_instance_unrelated_process_port_in_use() {
    let bin_path = env!("CARGO_BIN_EXE_whatsapp-digest");
    let temp_dir = tempfile::tempdir().expect("create temp dir");

    // Hold port open with a raw TCP listener (unrelated process)
    let dummy_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = dummy_listener.local_addr().expect("local addr").port();

    // Launch whatsapp-digest pointing to the busy port
    let output = Command::new(bin_path)
        .arg("--port")
        .arg(port.to_string())
        .arg("--data-dir")
        .arg(temp_dir.path())
        .arg("--no-browser")
        .arg("--no-tray")
        .output()
        .expect("execute whatsapp-digest on busy port");

    drop(dummy_listener);

    let combined_logs = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        !output.status.success(),
        "Expected whatsapp-digest to fail when port is held by unrelated process, but it succeeded."
    );

    assert!(
        combined_logs.contains("already in use by another process"),
        "Logs should state port is already in use by another process. Logs:\n{}",
        combined_logs
    );

    assert!(
        combined_logs.contains("--port <other>"),
        "Logs should suggest --port <other>. Logs:\n{}",
        combined_logs
    );
}

#[test]
fn test_server_mode_fails_fast_on_port_conflict() {
    let bin_path = env!("CARGO_BIN_EXE_whatsapp-digest");
    let temp_dir = tempfile::tempdir().expect("create temp dir");

    let dummy_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = dummy_listener.local_addr().expect("local addr").port();

    let output = Command::new(bin_path)
        .arg("--server")
        .arg("--allow-unauthenticated")
        .arg("--port")
        .arg(port.to_string())
        .arg("--data-dir")
        .arg(temp_dir.path())
        .output()
        .expect("execute whatsapp-digest in --server mode on busy port");

    drop(dummy_listener);

    assert!(
        !output.status.success(),
        "Expected --server mode to fail fast when port is already in use"
    );
}

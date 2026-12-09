//! Integration tests for the port guard.
//!
//! The guard exists because a server already listening on the port answers the health checks, so
//! every step "succeeds" against a process we did not start and the table describes somebody else's
//! model. Measured the hard way: a concurrent run turned a deliberately broken server binary into a
//! normal-looking row. That is the failure this test pins down.

use std::net::TcpListener;
use std::process::Command;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_context-ceiling")
}

#[test]
fn refuses_to_run_when_the_port_is_already_taken() {
    // hold a real listening socket for the duration
    let held = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    let port = held.local_addr().unwrap().port();

    let out = Command::new(binary())
        .args([
            "--bin", "/bin/false",
            "--model", "/dev/null",
            "--contexts", "1024",
            "--port", &port.to_string(),
        ])
        .output()
        .expect("run the binary");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "must refuse with exit 2 when the port is busy; stdout={} stderr={stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        stderr.contains("already listening"),
        "the refusal must say why: {stderr}"
    );
    drop(held);
}

/// The control. Same command, a free port: the guard must NOT fire, and the failure must be the
/// broken server binary rather than a refusal.
#[test]
fn a_free_port_is_not_refused() {
    let out = Command::new(binary())
        .args([
            "--bin", "/bin/false",
            "--model", "/dev/null",
            "--contexts", "1024",
            "--port", "8097",
        ])
        .output()
        .expect("run the binary");

    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stderr.contains("already listening"),
        "a free port must not trigger the guard: {stderr}"
    );
    assert!(
        stdout.contains("did not start"),
        "a binary that exits immediately must be reported as a start failure, got: {stdout}"
    );
}

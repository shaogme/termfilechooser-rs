use std::process::Command;

#[test]
fn daemon_help_uses_stdout_and_diagnostics_use_stderr() {
    let help = Command::new(env!("CARGO_BIN_EXE_termfilechooser-daemon"))
        .arg("--help")
        .output()
        .expect("daemon help should run");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage:"));
    assert!(help.stderr.is_empty());

    let invalid = Command::new(env!("CARGO_BIN_EXE_termfilechooser-daemon"))
        .arg("--invalid")
        .output()
        .expect("daemon argument check should run");
    assert_eq!(invalid.status.code(), Some(1));
    assert!(invalid.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&invalid.stderr);
    assert!(diagnostic.contains("ERROR"));
    assert!(diagnostic.contains("termfilechooser_daemon:"));
    assert!(diagnostic.contains("daemon_failed"));
    assert!(!diagnostic.contains('\u{1b}'));
}

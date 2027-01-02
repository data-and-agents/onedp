use std::process::Command;

#[test]
fn synthetic_dataset_replays() {
    let status = Command::new("python3")
        .args(["-B", "tests/reliability.py", "-v"])
        .env("ONEDP", env!("CARGO_BIN_EXE_onedp"))
        .status()
        .expect("Python 3 is required for synthetic dataset replays");
    assert!(status.success());
}

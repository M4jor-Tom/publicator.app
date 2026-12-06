use std::process::Command;

#[test]
fn cli_uses_embedded_schema_outside_the_checkout() {
    let external = tempfile::tempdir().unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_publicator"))
        .current_dir(external.path())
        .arg("validate")
        .arg("--data-dir")
        .arg(external.path())
        .status()
        .unwrap();
    assert!(status.success());
}

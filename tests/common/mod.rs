use std::path::Path;
use std::process::Command;

pub fn executable(path: &Path, contents: &[u8]) {
    let staged = path.with_extension("staged");
    std::fs::write(&staged, contents).unwrap();
    let status = Command::new("install")
        .args(["-m", "755"])
        .arg(&staged)
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::remove_file(staged).unwrap();
}

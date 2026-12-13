use std::{fs, path::PathBuf, process::Command};

use rustrgb_vision::config::Config;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let path = std::env::temp_dir().join(format!(
            "vision-config-test-{:032x}",
            u128::from_be_bytes(random)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn apply_validates_and_keeps_a_recoverable_previous_configuration() {
    let directory = Directory::new();
    let incoming = directory.0.join("download.json");
    let active = directory.0.join("config.json");
    let backup = directory.0.join("config.json.previous");
    let app = env!("CARGO_BIN_EXE_rustrgb-vision");
    let apply = || {
        Command::new(app)
            .arg("--apply-config")
            .arg(&incoming)
            .arg(&active)
            .output()
            .unwrap()
    };

    fs::write(
        &incoming,
        br#"{"version":0,"web_port":8123,"output_enabled":true,"destination":"127.0.0.1:19447"}"#,
    )
    .unwrap();
    assert!(apply().status.success());
    assert_eq!(Config::read(&active).unwrap().version, 1);
    assert!(!backup.exists());
    fs::write(&incoming, br#"{"version":1,"web_port":8124}"#).unwrap();
    assert!(apply().status.success());
    assert_eq!(Config::read(&active).unwrap().web_port, 8124);
    assert_eq!(Config::read(&backup).unwrap().web_port, 8123);

    fs::write(&incoming, br#"{"version":8}"#).unwrap();
    assert!(!apply().status.success());
    assert_eq!(Config::read(&active).unwrap().web_port, 8124);

    fs::write(&active, b"{").unwrap();
    let strict = Command::new(app)
        .arg("--check-config")
        .arg(&active)
        .output()
        .unwrap();
    assert!(!strict.status.success());
    let (recovered, used_backup) = Config::read_for_startup(&active).unwrap();
    assert!(used_backup);
    assert_eq!(recovered.web_port, 8123);
    assert!(!recovered.output_enabled);
    assert!(Config::read(&backup).unwrap().output_enabled);
    assert_eq!(fs::read(&active).unwrap(), b"{");

    fs::write(&incoming, br#"{"version":1,"web_port":8125}"#).unwrap();
    assert!(apply().status.success());
    assert_eq!(Config::read(&active).unwrap().web_port, 8125);
    assert_eq!(Config::read(&backup).unwrap().web_port, 8123);
}

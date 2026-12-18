use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::tempdir;

const BINARY: &str = env!("CARGO_BIN_EXE_rinnegan");

fn run_version(binary: &Path, cwd: &Path, unprivileged: bool) -> Output {
    let mut command = Command::new(binary);
    command.current_dir(cwd).args(["doctor", "--version"]);
    use_unprivileged_account(&mut command, unprivileged);
    command.output().expect("launch version receipt")
}

fn parse_receipt(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty(), "unexpected diagnostic");
    serde_json::from_slice(&output.stdout).expect("version report is JSON")
}

fn assert_empty(path: &Path) {
    assert!(
        fs::read_dir(path)
            .expect("inspect test directory")
            .next()
            .is_none(),
        "command wrote to {}",
        path.display()
    );
}

#[test]
fn build_receipt() {
    let root = tempdir().expect("create fixture");
    let writable = root.path().join("writable");
    let readonly = root.path().join("readonly");
    fs::create_dir(&writable).expect("create writable cwd");
    fs::create_dir(&readonly).expect("create readonly cwd");

    let unprivileged = running_as_unix_root();
    let mut binary = Path::new(BINARY).to_path_buf();
    if unprivileged {
        // The build may reside under a private root-owned directory. A byte-for-byte
        // copy gives the unprivileged account access to the exact same executable.
        make_publicly_accessible(root.path());
        let copy = root.path().join("rinnegan");
        fs::copy(&binary, &copy).expect("copy built binary for unprivileged execution");
        make_publicly_accessible(&copy);
        binary = copy;
    }

    let first = run_version(&binary, &writable, false);
    let restriction = WriteRestriction::apply(&readonly);
    assert_cannot_create_file(&readonly, unprivileged);
    let second = run_version(&binary, &readonly, unprivileged);

    assert_eq!(parse_receipt(&first), parse_receipt(&second));
    assert_eq!(first.stdout, second.stdout);
    assert_empty(&writable);
    assert_empty(&readonly);
    drop(restriction);
}

#[test]
fn bad_command() {
    let cwd = tempdir().expect("create fixture");
    let cases: &[(&[&str], &str)] = &[
        (&["definitely-not-a-command"], "definitely-not-a-command"),
        (&["doctor"], "--version"),
        (
            &["doctor", "--version", "--config", "unused.toml"],
            "--config",
        ),
    ];
    for (args, expected) in cases {
        let result = Command::new(BINARY)
            .args(*args)
            .current_dir(cwd.path())
            .output()
            .expect("launch invalid command");

        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        let diagnostic = String::from_utf8(result.stderr).expect("diagnostic text");
        assert!(diagnostic.contains("CONFIG"));
        assert!(diagnostic.contains(expected));
        assert_empty(cwd.path());
    }
}

#[test]
fn clean_build() {
    // The external build harness performs the repeated locked release builds and
    // dependency-tree comparison. This integration scenario checks the resulting
    // package/target identity without starting nested Cargo processes.
    let cwd = tempdir().expect("create fixture");
    let receipt = parse_receipt(&run_version(Path::new(BINARY), cwd.path(), false));

    assert_eq!(receipt["version"], env!("CARGO_PKG_VERSION"));
    let target = receipt["target"].as_str().expect("embedded target triple");
    assert_eq!(target, env!("RINNEGAN_EMBEDDED_TARGET"));
    assert_eq!(target.split('-').next(), Some(std::env::consts::ARCH));
    assert!(target.split('-').any(|part| part == std::env::consts::OS));
    let revision = env!("RINNEGAN_EMBEDDED_REVISION");
    assert_eq!(
        receipt.get("revision").and_then(Value::as_str),
        (!revision.is_empty()).then_some(revision)
    );
    assert_empty(cwd.path());
}

#[cfg(unix)]
struct WriteRestriction {
    path: std::path::PathBuf,
    original: fs::Permissions,
}

#[cfg(unix)]
impl WriteRestriction {
    fn apply(path: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt;

        let original = fs::metadata(path).expect("read permissions").permissions();
        fs::set_permissions(path, fs::Permissions::from_mode(0o555))
            .expect("remove directory write bits");
        Self {
            path: path.into(),
            original,
        }
    }
}

#[cfg(unix)]
impl Drop for WriteRestriction {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.path, self.original.clone());
    }
}

#[cfg(unix)]
fn running_as_unix_root() -> bool {
    let result = Command::new("id")
        .arg("-u")
        .output()
        .expect("get effective uid");
    assert!(result.status.success());
    String::from_utf8_lossy(&result.stdout).trim() == "0"
}

#[cfg(unix)]
fn use_unprivileged_account(command: &mut Command, unprivileged: bool) {
    use std::os::unix::process::CommandExt;

    if unprivileged {
        command.uid(65534).gid(65534);
    }
}

#[cfg(unix)]
fn make_publicly_accessible(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("grant fixture access");
}

#[cfg(unix)]
fn assert_cannot_create_file(path: &Path, unprivileged: bool) {
    if unprivileged {
        let mut probe = Command::new("touch");
        probe.current_dir(path).arg("write-probe");
        use_unprivileged_account(&mut probe, true);
        let result = probe.output().expect("launch unprivileged write probe");
        assert!(!result.status.success(), "readonly cwd allowed a write");
        assert!(!path.join("write-probe").exists());
    } else {
        assert_write_denied(path);
    }
}

#[cfg(windows)]
struct WriteRestriction {
    path: std::path::PathBuf,
}

#[cfg(windows)]
impl WriteRestriction {
    fn apply(path: &Path) -> Self {
        // Directory readonly attributes are insufficient on Windows. Deny file
        // and subdirectory creation in the disposable directory's explicit ACL.
        let restriction = Self { path: path.into() };
        let result = Command::new("icacls")
            .arg(path)
            .args(["/deny", "*S-1-1-0:(WD,AD)"])
            .output()
            .expect("apply directory ACL");
        assert!(
            result.status.success(),
            "cannot restrict directory: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        restriction
    }
}

#[cfg(windows)]
impl Drop for WriteRestriction {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.path)
            .args(["/remove:d", "*S-1-1-0"])
            .output();
    }
}

#[cfg(windows)]
fn running_as_unix_root() -> bool {
    false
}

#[cfg(windows)]
fn use_unprivileged_account(_command: &mut Command, _unprivileged: bool) {}

#[cfg(windows)]
fn make_publicly_accessible(_path: &Path) {}

#[cfg(windows)]
fn assert_cannot_create_file(path: &Path, _unprivileged: bool) {
    assert_write_denied(path);
}

fn assert_write_denied(path: &Path) {
    let probe = path.join("write-probe");
    let error = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .expect_err("readonly cwd allowed a write");
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(!probe.exists());
}

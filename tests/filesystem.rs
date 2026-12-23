use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command},
    thread::sleep,
    time::Duration,
};
use tempfile::{TempDir, tempdir};

fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(directory)
        .args([
            "-c",
            "user.name=basechangefs",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
struct Workspace {
    root: TempDir,
    base: PathBuf,
    change: PathBuf,
    mount: PathBuf,
    server: Option<Child>,
}
impl Workspace {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let base = root.path().join("base");
        let change = root.path().join("change");
        let mount = root.path().join("mount");
        fs::create_dir(&mount).unwrap();
        for name in ["base", "change"] {
            git(root.path(), &["init", "-q", name]);
        }
        fs::write(base.join("README.md"), "first\n2\n3\n4\n5\n6\n7\n8\nlast\n").unwrap();
        fs::write(base.join("Cargo.toml"), "original\n").unwrap();
        git(&base, &["add", "."]);
        git(&base, &["commit", "-qm", "Initial base"]);
        let workspace = Self {
            root,
            base,
            change,
            mount,
            server: None,
        };
        assert!(workspace.command("init").status().unwrap().success());
        workspace
    }
    fn command(&self, action: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_basechangefs"));
        command
            .current_dir(self.root.path())
            .arg(action)
            .arg(&self.base)
            .arg(&self.change);
        if action == "mount" {
            command.arg(&self.mount);
        }
        command
    }
    fn start(&mut self) {
        self.server = Some(self.command("mount").spawn().unwrap());
        for _ in 0..200 {
            if self.mount.join("README.md").exists() || self.mount.join("base-commit").exists() {
                return;
            }
            assert!(self.server.as_mut().unwrap().try_wait().unwrap().is_none());
            sleep(Duration::from_millis(25));
        }
        panic!("mount timeout")
    }
    fn stop(&mut self) {
        let mut server = self.server.take().unwrap();
        assert!(
            Command::new("fusermount3")
                .arg("-u")
                .arg(&self.mount)
                .status()
                .unwrap()
                .success()
        );
        assert!(server.wait().unwrap().success());
    }
    fn patch(&self) -> Vec<u8> {
        fs::read(self.change.join("changes.patch")).unwrap()
    }
    fn commit(&self) {
        git(&self.change, &["add", "."]);
        git(&self.change, &["commit", "-qm", "Record change"]);
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if let Some(server) = &mut self.server {
            let _ = Command::new("fusermount3")
                .arg("-uz")
                .arg(&self.mount)
                .status();
            let _ = server.wait();
        }
    }
}

#[test]
fn persistence() {
    let mut workspace = Workspace::new();
    workspace.start();
    assert!(
        !workspace
            .command("rebase")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!workspace.mount.join(".git").exists());
    let document = workspace.mount.join("README.md");
    let source = workspace.base.join("README.md");
    let original = fs::read(&source).unwrap();
    let mut file = fs::File::create(&document).unwrap();
    file.write_all(b"replaced\n").unwrap();
    file.sync_all().unwrap();
    assert!(
        String::from_utf8(workspace.patch())
            .unwrap()
            .contains("+replaced")
    );
    drop(file);
    fs::write(&document, &original).unwrap();
    assert!(workspace.patch().is_empty());
    fs::remove_file(workspace.mount.join("Cargo.toml")).unwrap();
    let directory = workspace.mount.join("src");
    fs::create_dir(&directory).unwrap();
    let binary = directory.join("main.rs");
    fs::write(&binary, [1, 0, 255]).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("src/main.rs", workspace.mount.join("changes.patch")).unwrap();
    fs::rename(&document, workspace.mount.join("base-commit")).unwrap();
    workspace.stop();
    assert_eq!(fs::read(source).unwrap(), original);
    assert_eq!(git(&workspace.base, &["status", "--porcelain"]), "");
    let renamed = workspace.change.join("changes.patch");
    assert!(
        String::from_utf8(fs::read(renamed).unwrap())
            .unwrap()
            .contains("GIT binary patch")
    );
    workspace.start();
    assert_eq!(fs::read(&binary).unwrap(), [1, 0, 255]);
    assert_ne!(binary.metadata().unwrap().permissions().mode() & 0o111, 0);
    assert_eq!(
        fs::read_link(workspace.mount.join("changes.patch")).unwrap(),
        Path::new("src/main.rs")
    );
    assert_eq!(
        fs::read(workspace.mount.join("base-commit")).unwrap(),
        original
    );
    assert!(!document.exists() && !workspace.mount.join("Cargo.toml").exists());
    workspace.stop();
}

#[test]
fn upstream() {
    let mut workspace = Workspace::new();
    workspace.start();
    let document = workspace.mount.join("README.md");
    let source = workspace.base.join("README.md");
    let original = fs::read_to_string(&source).unwrap();
    fs::write(&document, original.replace("first", "ours")).unwrap();
    workspace.stop();
    assert!(
        !workspace
            .command("rebase")
            .output()
            .unwrap()
            .status
            .success()
    );
    workspace.commit();
    fs::write(&source, original.replace("last", "upstream")).unwrap();
    git(&workspace.base, &["commit", "-qam", "Advance base"]);
    workspace.start();
    assert!(fs::read_to_string(&document).unwrap().contains("last"));
    workspace.stop();
    assert!(workspace.command("rebase").status().unwrap().success());
    workspace.start();
    assert_eq!(
        fs::read_to_string(&document).unwrap(),
        original
            .replace("first", "ours")
            .replace("last", "upstream")
    );
    workspace.stop();
    workspace.commit();
    fs::write(
        &source,
        original
            .replace("first", "conflict")
            .replace("last", "upstream"),
    )
    .unwrap();
    git(&workspace.base, &["commit", "-qam", "Conflicting change"]);
    assert!(
        !workspace
            .command("rebase")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(git(&workspace.change, &["status", "--porcelain"]).is_empty());
    workspace.start();
    assert!(fs::read_to_string(document).unwrap().starts_with("ours"));
    workspace.stop();
}

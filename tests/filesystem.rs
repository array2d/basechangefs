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
        let mount = root.path().join("merge");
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
            if self.mount.join("README.md").exists() || self.mount.join("main.rs").exists() {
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

#[test]
fn original_paths() {
    let mut workspace = Workspace::new();
    let document = workspace.mount.join("README.md");
    let copy = workspace.change.join("README.md");
    let source = workspace.base.join("README.md");
    let original = fs::read(&source).unwrap();
    workspace.start();
    assert!(!workspace.mount.join(".basechangefs").exists());
    assert_eq!(fs::read(&document).unwrap(), original);
    assert!(!copy.exists());
    let mut file = fs::OpenOptions::new().append(true).open(&document).unwrap();
    file.write_all(b"extra\n").unwrap();
    file.sync_all().unwrap();
    assert_eq!(
        fs::read(&copy).unwrap(),
        [original.as_slice(), b"extra\n"].concat()
    );
    assert_eq!(fs::read(&source).unwrap(), original);
    drop(file);
    fs::write(&document, &original).unwrap();
    workspace.stop();
    assert!(!copy.exists());
    workspace.start();
    let replacement = workspace.mount.join("main.rs");
    fs::write(&replacement, &original).unwrap();
    fs::rename(&replacement, &document).unwrap();
    assert!(!copy.exists());
    fs::set_permissions(&document, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(copy.is_file());
    fs::set_permissions(&document, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!copy.exists());
    fs::remove_file(workspace.mount.join("Cargo.toml")).unwrap();
    let directory = workspace.mount.join("src");
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("main.rs"), [0, 255, 1]).unwrap();
    symlink("src/main.rs", workspace.mount.join("main.rs")).unwrap();
    workspace.stop();
    assert_eq!(
        fs::read(workspace.change.join("src/main.rs")).unwrap(),
        [0, 255, 1]
    );
    assert!(
        fs::read_to_string(workspace.change.join(".basechangefs"))
            .unwrap()
            .ends_with("/Cargo.toml\n")
    );
    workspace.start();
    assert_eq!(
        fs::read(workspace.mount.join("main.rs")).unwrap(),
        [0, 255, 1]
    );
    assert!(!workspace.mount.join("Cargo.toml").exists());
    fs::rename(&document, directory.join("README.md")).unwrap();
    workspace.stop();
    assert_eq!(
        fs::read(workspace.change.join("src/README.md")).unwrap(),
        original
    );
    assert_eq!(git(&workspace.base, &["status", "--porcelain"]), "");
}

#[test]
fn nested_rules() {
    let mut workspace = Workspace::new();
    let base = workspace.base.join("src");
    fs::create_dir(&base).unwrap();
    for name in ["main.rs", "change.rs", "repository.rs", "filesystem.rs"] {
        fs::write(base.join(name), "upstream").unwrap();
    }
    git(&workspace.base, &["add", "."]);
    git(&workspace.base, &["commit", "-qm", "Add sources"]);
    workspace.commit();
    assert!(workspace.command("rebase").status().unwrap().success());
    fs::OpenOptions::new()
        .append(true)
        .open(workspace.change.join(".basechangefs"))
        .unwrap()
        .write_all(b"src/*.rs\n")
        .unwrap();
    let change = workspace.change.join("src");
    fs::create_dir(&change).unwrap();
    fs::write(change.join(".basechangefs"), "!main.rs\n").unwrap();
    fs::write(change.join("repository.rs"), "upstream").unwrap();
    fs::write(change.join("change.rs"), "local").unwrap();
    workspace.start();
    let view = workspace.mount.join("src");
    assert_eq!(
        fs::read_to_string(view.join("main.rs")).unwrap(),
        "upstream"
    );
    assert_eq!(fs::read_to_string(view.join("change.rs")).unwrap(), "local");
    assert!(!view.join("repository.rs").exists());
    assert!(!change.join("repository.rs").exists());
    assert!(!view.join("filesystem.rs").exists());
    fs::remove_file(view.join("main.rs")).unwrap();
    fs::write(view.join("filesystem.rs"), "local").unwrap();
    workspace.stop();
    assert_eq!(
        fs::read_to_string(change.join(".basechangefs")).unwrap(),
        "!main.rs\n/main.rs\n"
    );
    workspace.commit();
    fs::write(base.join("change.rs"), "different").unwrap();
    fs::write(base.join("filesystem.rs"), "local").unwrap();
    git(&workspace.base, &["commit", "-qam", "Update hidden files"]);
    assert!(workspace.command("rebase").status().unwrap().success());
    assert!(!change.join("filesystem.rs").exists());
    workspace.start();
    assert!(!view.join("main.rs").exists());
    assert!(!view.join("filesystem.rs").exists());
    assert_eq!(fs::read_to_string(view.join("change.rs")).unwrap(), "local");
    workspace.stop();
}

#[test]
fn directory_move() {
    let mut workspace = Workspace::new();
    fs::create_dir(workspace.base.join("src")).unwrap();
    fs::write(workspace.base.join("src/main.rs"), "original").unwrap();
    git(&workspace.base, &["add", "."]);
    git(&workspace.base, &["commit", "-qm", "Add directory"]);
    workspace.commit();
    assert!(workspace.command("rebase").status().unwrap().success());
    workspace.start();
    fs::rename(workspace.mount.join("src"), workspace.mount.join("tests")).unwrap();
    workspace.stop();
    workspace.start();
    assert!(!workspace.mount.join("src").exists());
    assert_eq!(
        fs::read_to_string(workspace.mount.join("tests/main.rs")).unwrap(),
        "original"
    );
    workspace.stop();
}

#[test]
fn converged_files() {
    let mut workspace = Workspace::new();
    let change = workspace.change.join("README.md");
    let base = workspace.base.join("README.md");
    fs::copy(&base, &change).unwrap();
    workspace.start();
    assert!(!change.exists());
    let document = workspace.mount.join("README.md");
    fs::write(&document, "same upstream edit").unwrap();
    workspace.stop();
    workspace.commit();
    fs::write(&base, "same upstream edit").unwrap();
    git(
        &workspace.base,
        &["commit", "-qam", "Adopt downstream change"],
    );
    assert!(workspace.command("rebase").status().unwrap().success());
    assert!(!change.exists());
    workspace.start();
    assert_eq!(fs::read_to_string(document).unwrap(), "same upstream edit");
    workspace.stop();
}

#[test]
fn live_directories() {
    let mut workspace = Workspace::new();
    workspace.start();
    let document = workspace.mount.join("README.md");
    let original = workspace.base.join("README.md");
    let local = workspace.change.join("README.md");
    let rules = workspace.change.join(".basechangefs");
    let header = fs::read_to_string(&rules).unwrap();
    fs::write(&original, "base edited").unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "base edited");
    fs::write(&local, "independent").unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "independent");
    fs::write(&original, "base newest").unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "independent");
    fs::remove_file(&local).unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "base newest");
    fs::write(&rules, format!("{header}/README.md\n")).unwrap();
    assert!(!document.exists());
    fs::write(&document, "local").unwrap();
    assert_eq!(fs::read_to_string(&local).unwrap(), "local");
    fs::remove_file(&local).unwrap();
    assert!(!document.exists());
    fs::write(&rules, header).unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "base newest");
    let directory = workspace.base.join("src");
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("main.rs"), "added").unwrap();
    let view = workspace.mount.join("src");
    assert_eq!(fs::read_dir(&view).unwrap().count(), 1);
    fs::rename(directory.join("main.rs"), directory.join("change.rs")).unwrap();
    assert!(!view.join("main.rs").exists());
    assert_eq!(fs::read_to_string(view.join("change.rs")).unwrap(), "added");
    let changes = workspace.change.join("src");
    fs::create_dir(&changes).unwrap();
    fs::write(changes.join(".basechangefs"), "*.rs\n").unwrap();
    assert_eq!(fs::read_dir(&view).unwrap().count(), 0);
    fs::remove_file(changes.join(".basechangefs")).unwrap();
    assert_eq!(fs::read_dir(&view).unwrap().count(), 1);
    fs::remove_file(directory.join("change.rs")).unwrap();
    assert_eq!(fs::read_dir(&view).unwrap().count(), 0);
    workspace.stop();
    assert_eq!(fs::read_dir(&workspace.mount).unwrap().count(), 0);
}

#[test]
fn concurrent_writers() {
    let mut workspace = Workspace::new();
    workspace.start();
    let base = &workspace.base;
    let change = &workspace.change;
    let merge = &workspace.mount;
    std::thread::scope(|scope| {
        for (root, view, name) in [
            (base, merge, "README.md"),
            (change, merge, "Cargo.toml"),
            (merge, change, "main.rs"),
        ] {
            scope.spawn(move || {
                for value in 0..40 {
                    let bytes = format!("{name}-{value}");
                    fs::write(root.join(name), &bytes).unwrap();
                    assert_eq!(fs::read_to_string(view.join(name)).unwrap(), bytes);
                }
            });
        }
    });
    let mut writer = fs::OpenOptions::new()
        .append(true)
        .open(merge.join("README.md"))
        .unwrap();
    let replacement = change.join("repository.rs");
    fs::write(&replacement, "replacement").unwrap();
    fs::rename(replacement, change.join("README.md")).unwrap();
    writer.write_all(b"old descriptor").unwrap();
    drop(writer);
    assert_eq!(
        fs::read_to_string(merge.join("README.md")).unwrap(),
        "replacement"
    );
    assert_eq!(
        fs::read_to_string(base.join("README.md")).unwrap(),
        "README.md-39"
    );
    workspace.stop();
}

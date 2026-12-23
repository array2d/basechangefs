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
        Self {
            root,
            base,
            change,
            mount,
            server: None,
        }
    }
    fn start(&mut self) {
        self.server = Some(
            Command::new(env!("CARGO_BIN_EXE_basechangefs"))
                .current_dir(self.root.path())
                .arg("mount")
                .arg(&self.base)
                .arg(&self.change)
                .arg(&self.mount)
                .spawn()
                .unwrap(),
        );
        for _ in 0..200 {
            if self.mount.join("README.md").exists() || self.mount.join("main.rs").exists() {
                return;
            }
            assert!(self.server.as_mut().unwrap().try_wait().unwrap().is_none());
            sleep(Duration::from_millis(25));
        }
        panic!("mount timeout")
    }
    fn unmount(&self) -> bool {
        #[cfg(target_os = "linux")]
        let mut command = Command::new("fusermount3");
        #[cfg(target_os = "linux")]
        command.arg("-uz");
        #[cfg(target_os = "macos")]
        let mut command = Command::new("umount");
        command.arg(&self.mount).status().unwrap().success()
    }
    fn stop(&mut self) {
        assert!(self.unmount());
        assert!(self.server.take().unwrap().wait().unwrap().success());
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if let Some(mut server) = self.server.take() {
            if !self.unmount() {
                let _ = server.kill();
            }
            let _ = server.wait();
        }
    }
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
    let manifest = workspace.mount.join("Cargo.toml");
    assert!(fs::remove_file(&manifest).is_err());
    fs::write(&manifest, "edited").unwrap();
    fs::remove_file(&manifest).unwrap();
    assert_eq!(fs::read_to_string(&manifest).unwrap(), "original\n");
    let directory = workspace.mount.join("src");
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("main.rs"), [0, 255, 1]).unwrap();
    symlink("src/main.rs", workspace.mount.join("main.rs")).unwrap();
    workspace.stop();
    assert_eq!(
        fs::read(workspace.change.join("src/main.rs")).unwrap(),
        [0, 255, 1]
    );
    workspace.start();
    assert_eq!(
        fs::read(workspace.mount.join("main.rs")).unwrap(),
        [0, 255, 1]
    );
    assert!(manifest.exists());
    fs::write(&document, "local").unwrap();
    fs::rename(&document, directory.join("README.md")).unwrap();
    workspace.stop();
    assert_eq!(
        fs::read(workspace.change.join("src/README.md")).unwrap(),
        b"local"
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
    workspace.start();
    workspace.stop();
    fs::OpenOptions::new()
        .append(true)
        .open(workspace.change.join(".basechangefs"))
        .unwrap()
        .write_all(b"base /src/*.rs\n")
        .unwrap();
    let change = workspace.change.join("src");
    fs::create_dir(&change).unwrap();
    fs::write(change.join(".basechangefs"), "change /main.rs\n").unwrap();
    fs::write(change.join("main.rs"), "local").unwrap();
    fs::write(change.join("change.rs"), "local").unwrap();
    workspace.start();
    let view = workspace.mount.join("src");
    assert_eq!(fs::read_to_string(view.join("main.rs")).unwrap(), "local");
    assert_eq!(
        fs::read_to_string(view.join("change.rs")).unwrap(),
        "upstream"
    );
    assert!(fs::write(view.join("change.rs"), "edit").is_err());
    fs::remove_file(change.join(".basechangefs")).unwrap();
    assert_eq!(
        fs::read_to_string(view.join("main.rs")).unwrap(),
        "upstream"
    );
    workspace.stop();
}

#[test]
fn directory_move() {
    let mut workspace = Workspace::new();
    workspace.start();
    fs::create_dir(workspace.mount.join("src")).unwrap();
    fs::write(workspace.mount.join("src/main.rs"), "original").unwrap();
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
    fs::write(&base, "same upstream edit").unwrap();
    git(
        &workspace.base,
        &["commit", "-qam", "Adopt downstream change"],
    );
    workspace.start();
    assert!(!change.exists());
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
    let revision = git(&workspace.base, &["rev-parse", "HEAD"]);
    assert!(header.starts_with(&format!("# This project uses basechangefs to keep local changes separate from upstream.\n# https://github.com/array2d/basechangefs\nbase {revision}")));
    fs::write(&original, "base edited").unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "base edited");
    fs::write(&local, "independent").unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "independent");
    fs::write(&original, "base newest").unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "independent");
    fs::remove_file(&local).unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "base newest");
    fs::write(&rules, format!("{header}base /README.md\n")).unwrap();
    assert!(fs::write(&document, "edit").is_err());
    fs::write(&local, "local").unwrap();
    assert_eq!(fs::read_to_string(&document).unwrap(), "base newest");
    assert_eq!(fs::read_to_string(&local).unwrap(), "local");
    fs::remove_file(&local).unwrap();
    assert!(document.exists());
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
    fs::write(changes.join("main.rs"), "other").unwrap();
    fs::write(changes.join(".basechangefs"), "base /*.rs\n").unwrap();
    assert_eq!(fs::read_dir(&view).unwrap().count(), 1);
    fs::remove_file(changes.join(".basechangefs")).unwrap();
    assert_eq!(fs::read_dir(&view).unwrap().count(), 2);
    fs::remove_file(changes.join("main.rs")).unwrap();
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

#[test]
fn independent_licenses() {
    let mut workspace = Workspace::new();
    let original = workspace.base.join("LICENSE");
    let local = workspace.change.join("LICENSE");
    let visible = workspace.mount.join("LICENSE");
    fs::write(&original, "upstream license").unwrap();
    git(&workspace.base, &["add", "LICENSE"]);
    git(&workspace.base, &["commit", "-qm", "Add upstream license"]);
    fs::write(&local, "local license").unwrap();
    assert_eq!(fs::read_to_string(&local).unwrap(), "local license");
    workspace.start();
    assert_eq!(fs::read_to_string(&visible).unwrap(), "upstream license");
    assert!(
        Command::new("cmp")
            .arg(&original)
            .arg(&visible)
            .status()
            .unwrap()
            .success()
    );
    assert!(fs::write(&visible, "edit").is_err());
    assert!(fs::remove_file(&visible).is_err());
    assert!(fs::rename(workspace.mount.join("README.md"), &visible).is_err());
    assert!(fs::rename(&visible, workspace.mount.join("main.rs")).is_err());
    fs::remove_file(&original).unwrap();
    assert!(!visible.exists());
    assert!(fs::write(&visible, "edit").is_err());
    assert_eq!(fs::read_to_string(&local).unwrap(), "local license");
    fs::write(&original, "local license").unwrap();
    workspace.stop();
    git(&workspace.base, &["commit", "-qam", "Adopt identical text"]);
    workspace.start();
    assert_eq!(fs::read_to_string(&local).unwrap(), "local license");
    workspace.stop();
}

#[test]
fn explicit_layers() {
    let mut workspace = Workspace::new();
    let configuration = workspace.change.join(".basechangefs");
    let manifest = workspace.mount.join("Cargo.toml");
    let local = workspace.change.join("Cargo.toml");
    let rules = "base /Cargo.toml\nchange /Cargo.toml\n";
    fs::write(&configuration, rules).unwrap();
    workspace.start();
    assert!(!manifest.exists());
    fs::write(&manifest, "original\n").unwrap();
    assert!(local.exists());
    fs::write(&configuration, "base /Cargo.toml\n").unwrap();
    assert!(fs::write(&manifest, "modified").is_err());
    fs::write(&configuration, rules).unwrap();
    workspace.stop();
    workspace.start();
    assert_eq!(fs::read_to_string(&manifest).unwrap(), "original\n");
    fs::remove_file(&manifest).unwrap();
    assert!(!manifest.exists());
    workspace.stop();
    assert_eq!(fs::read_to_string(configuration).unwrap(), rules);
}

#[test]
fn rejects_invalid_mount() {
    let workspace = Workspace::new();
    let result = Command::new(env!("CARGO_BIN_EXE_basechangefs"))
        .arg("mount")
        .arg(&workspace.base)
        .arg(&workspace.change)
        .arg(&workspace.change)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("use a separate empty mount directory")
    );
    assert!(!workspace.change.join(".basechangefs").exists());
}

#[test]
fn preserve_explicit_writer() {
    let mut workspace = Workspace::new();
    let configuration = workspace.change.join(".basechangefs");
    fs::write(&configuration, "change /Cargo.toml\n").unwrap();
    workspace.start();
    let mut writer = fs::File::create(workspace.mount.join("Cargo.toml")).unwrap();
    writer.write_all(b"original\n").unwrap();
    fs::write(&configuration, "").unwrap();
    drop(writer);
    workspace.stop();
    assert_eq!(
        fs::read_to_string(workspace.change.join("Cargo.toml")).unwrap(),
        "original\n"
    );
}

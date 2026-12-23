use anyhow::{Result, ensure};
use std::{path::Path, process::Command};
use tempfile::TempDir;

pub fn git(directory: &Path, arguments: &[&str]) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(key);
    }
    let output = command
        .current_dir(directory)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.autocrlf=false",
        ])
        .args(arguments)
        .output()?;
    ensure!(
        output.status.success(),
        "git {} failed: {}{}",
        arguments[0],
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(output.stdout)
}

pub fn head(base: &Path) -> Result<String> {
    Ok(
        String::from_utf8(git(base, &["rev-parse", "--verify", "HEAD^{commit}"])?)?
            .trim()
            .to_owned(),
    )
}

pub fn checkout(base: &Path, commit: &str) -> Result<TempDir> {
    let directory = tempfile::tempdir()?;
    let path = directory.path();
    git(
        path,
        &[
            "clone",
            "--quiet",
            "--shared",
            "--no-checkout",
            "--",
            base.to_str()
                .ok_or_else(|| anyhow::anyhow!("base path must be UTF-8"))?,
            ".",
        ],
    )?;
    git(path, &["checkout", "--quiet", "--detach", commit])?;
    ensure!(
        git(
            path,
            &["ls-files", "--", ".basechangefs", "**/.basechangefs"]
        )?
        .is_empty(),
        "reserved .basechangefs in base"
    );
    let entries = git(path, &["ls-files", "--stage", "-z"])?;
    ensure!(
        !entries
            .split(|byte| *byte == 0)
            .any(|entry| entry.starts_with(b"160000 ")),
        "submodules are unsupported"
    );
    Ok(directory)
}

pub const RULES: &str = ".basechangefs";

pub fn files(root: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut result = Vec::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for item in std::fs::read_dir(directory)? {
            let item = item?;
            if item.file_name() == ".git" {
                continue;
            }
            let path = item.path();
            let kind = item.file_type()?;
            if kind.is_dir() {
                directories.push(path);
                continue;
            }
            ensure!(
                kind.is_file() || kind.is_symlink(),
                "unsupported file {}",
                path.display()
            );
            result.push(path.strip_prefix(root)?.to_owned());
        }
    }
    result.sort();
    Ok(result)
}

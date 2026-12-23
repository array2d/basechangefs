use crate::repository::{checkout, git, head};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempDir};

pub struct Change {
    pub directory: PathBuf,
    lock: File,
}

impl Change {
    pub fn open(base: &Path, directory: PathBuf) -> Result<Self> {
        ensure!(
            !base.starts_with(&directory) && !directory.starts_with(base),
            "repositories must be separate"
        );
        for path in [base, &directory] {
            ensure!(
                path.join(".git").is_dir(),
                "expected Git root {}",
                path.display()
            );
        }
        let lock = File::open(&directory)?;
        lock.try_lock()
            .context("change repository already in use")?;
        Ok(Self { directory, lock })
    }
    fn replace(&self, name: &str, data: &[u8]) -> Result<()> {
        let mut temporary = NamedTempFile::new_in(&self.directory)?;
        temporary.write_all(data)?;
        temporary.as_file().sync_all()?;
        temporary.persist(self.directory.join(name))?;
        self.lock.sync_all()?;
        Ok(())
    }
    pub fn initialize(&self, base: &Path) -> Result<()> {
        ensure!(
            fs::read_dir(&self.directory)?
                .all(|entry| entry.is_ok_and(|item| item.file_name() == ".git")),
            "change must be an empty Git repository"
        );
        let commit = head(base)?;
        self.replace("changes.patch", b"")?;
        self.replace("base-commit", format!("{commit}\n").as_bytes())
    }
    fn commit(&self) -> Result<String> {
        let value = fs::read_to_string(self.directory.join("base-commit"))?;
        let commit = value.trim();
        ensure!(
            matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid base commit"
        );
        Ok(commit.to_owned())
    }
    fn apply(&self, path: &Path, commit: &str, three_way: bool) -> Result<()> {
        let patch = self.directory.join("changes.patch");
        let contents = fs::read(&patch)?;
        if contents.is_empty() {
            return Ok(());
        }
        ensure!(
            contents.starts_with(format!("base {commit}\n").as_bytes()),
            "patch and base do not match"
        );
        let mode = if three_way { "--3way" } else { "--index" };
        git(
            path,
            &[
                "apply",
                mode,
                "--whitespace=nowarn",
                "--",
                patch.to_str().context("change path must be UTF-8")?,
            ],
        )?;
        Ok(())
    }
    pub fn checkout(&self, base: &Path) -> Result<TempDir> {
        let commit = self.commit()?;
        let directory = checkout(base, &commit)?;
        self.apply(directory.path(), &commit, false)?;
        Ok(directory)
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        git(path, &["add", "--all", "--force", "--", "."])?;
        let diff = git(
            path,
            &[
                "diff",
                "--cached",
                "--binary",
                "--full-index",
                "--find-renames",
                "--no-ext-diff",
                "--no-textconv",
                "HEAD",
                "--",
            ],
        )?;
        let mut patch = Vec::new();
        if !diff.is_empty() {
            writeln!(patch, "base {}", head(path)?)?;
            patch.extend(diff);
        }
        self.replace("changes.patch", &patch)
    }
    pub fn rebase(&self, base: &Path) -> Result<()> {
        let previous = self.commit()?;
        let next = head(base)?;
        ensure!(
            git(&self.directory, &["status", "--porcelain"])?.is_empty(),
            "commit change before rebase"
        );
        git(base, &["merge-base", "--is-ancestor", &previous, &next])?;
        git(
            &self.directory,
            &[
                "ls-files",
                "--error-unmatch",
                "--",
                "base-commit",
                "changes.patch",
            ],
        )?;
        let directory = checkout(base, &next)?;
        self.apply(directory.path(), &previous, true)?;
        self.save(directory.path())?;
        self.replace("base-commit", format!("{next}\n").as_bytes())
    }
}

use crate::repository::{RULES, files, git, head};
use anyhow::{Context, Result, bail, ensure};
use ignore::gitignore::GitignoreBuilder;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::NamedTempFile;

pub struct Change {
    pub directory: PathBuf,
    _lock: File,
}

fn replace(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().unwrap();
    let mut temporary = NamedTempFile::new_in(parent)?;
    temporary.write_all(data)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn rules_text(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "expected a regular file at {}",
        path.display()
    );
    Ok(fs::read_to_string(path)?)
}

#[derive(PartialEq)]
enum Content {
    File(Vec<u8>, bool),
    Link(PathBuf),
}
fn read(path: &Path) -> Result<Content> {
    let metadata = path.symlink_metadata()?;
    if metadata.is_symlink() {
        return Ok(Content::Link(fs::read_link(path)?));
    }
    ensure!(metadata.is_file(), "expected file {}", path.display());
    Ok(Content::File(
        fs::read(path)?,
        metadata.permissions().mode() & 0o100 != 0,
    ))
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
            )
        }
        let lock = File::open(&directory)?;
        lock.try_lock()
            .context("change repository already in use")?;
        Ok(Self {
            directory,
            _lock: lock,
        })
    }
    pub fn initialize(&self, base: &Path) -> Result<()> {
        ensure!(
            fs::read_dir(&self.directory)?
                .all(|entry| entry.is_ok_and(|item| item.file_name() == ".git")),
            "change must be empty"
        );
        replace(
            &self.directory.join(RULES),
            format!("base {}\n", head(base)?).as_bytes(),
            0o644,
        )
    }
    fn configuration(&self) -> Result<(String, String)> {
        let text = rules_text(&self.directory.join(RULES))?;
        let (line, patterns) = text.split_once('\n').unwrap_or((&text, ""));
        let commit = line
            .strip_prefix("base ")
            .context("expected base commit on first line")?;
        ensure!(
            matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid base commit"
        );
        Ok((commit.to_owned(), patterns.to_owned()))
    }
    pub fn rebase(&self, base: &Path) -> Result<()> {
        let (previous, patterns) = self.configuration()?;
        let next = head(base)?;
        ensure!(
            git(
                &self.directory,
                &[
                    "status",
                    "--porcelain",
                    "--ignored",
                    "--untracked-files=all"
                ]
            )?
            .is_empty(),
            "commit change before rebase"
        );
        git(
            &self.directory,
            &["ls-files", "--error-unmatch", "--", RULES],
        )?;
        git(base, &["merge-base", "--is-ancestor", &previous, &next])?;
        ensure!(
            git(base, &["status", "--porcelain"])?.is_empty(),
            "commit base before rebase"
        );
        let mut updates = Vec::new();
        for name in files(&self.directory)? {
            if name.ends_with(RULES) {
                continue;
            }
            let path = self.directory.join(&name);
            let local = read(&path)?;
            let before = version(base, &previous, &name)?;
            let after = version(base, &next, &name)?;
            if before.as_ref() == Some(&local) || after.as_ref() == Some(&local) {
                updates.push((path, None));
                continue;
            }
            if self.hidden(&name, false)? || before == after {
                continue;
            }
            let (Some(old), Some(new)) = (before, after) else {
                bail!("add or delete conflict {}", name.display())
            };
            let merged = merge(&path, &local, &old, &new)
                .with_context(|| format!("conflict {}", name.display()))?;
            if merged == new {
                updates.push((path, None))
            } else if merged != local {
                updates.push((path, Some(merged)))
            }
        }
        for (path, update) in updates {
            match update {
                None => fs::remove_file(path)?,
                Some(Content::File(bytes, executable)) => {
                    replace(&path, &bytes, if executable { 0o755 } else { 0o644 })?
                }
                Some(Content::Link(_)) => unreachable!(),
            }
        }
        replace(
            &self.directory.join(RULES),
            format!("base {next}\n{patterns}").as_bytes(),
            0o644,
        )
    }
    fn hidden(&self, name: &Path, directory: bool) -> Result<bool> {
        for parent in name.parent().into_iter().flat_map(Path::ancestors) {
            let path = self.directory.join(parent).join(RULES);
            if !path.try_exists()? {
                continue;
            }
            let mut builder = GitignoreBuilder::new(parent);
            for line in rules_text(&path)?
                .lines()
                .skip(usize::from(parent.as_os_str().is_empty()))
            {
                builder.add_line(Some(path.clone()), line)?;
            }
            let rules = builder.build()?;
            let matched = rules.matched_path_or_any_parents(name, directory);
            if !matched.is_none() {
                return Ok(matched.is_ignore());
            }
        }
        Ok(false)
    }
    pub fn live(self, base: PathBuf) -> Result<Tree> {
        self.configuration()?;
        let tree = Tree { base, change: self };
        for name in files(&tree.change.directory)? {
            if !name.ends_with(RULES) {
                tree.prune(&name)?
            }
        }
        Ok(tree)
    }
}

fn version(base: &Path, commit: &str, name: &Path) -> Result<Option<Content>> {
    let entry = git(
        base,
        &[
            "--literal-pathspecs",
            "ls-tree",
            "-z",
            commit,
            "--",
            name.to_str().context("expected UTF-8 path")?,
        ],
    )?;
    if entry.is_empty() {
        return Ok(None);
    }
    let header = std::str::from_utf8(entry.split(|byte| *byte == b'\t').next().unwrap())?;
    let fields: Vec<_> = header.split_whitespace().collect();
    ensure!(fields[1] == "blob", "file type conflict {}", name.display());
    let bytes = git(base, &["cat-file", "blob", fields[2]])?;
    Ok(Some(match fields[0] {
        "120000" => Content::Link(std::ffi::OsString::from_vec(bytes).into()),
        mode => Content::File(bytes, mode == "100755"),
    }))
}

fn merge(path: &Path, local: &Content, old: &Content, new: &Content) -> Result<Content> {
    let (
        Content::File(local, mode),
        Content::File(previous, previous_mode),
        Content::File(upstream, upstream_mode),
    ) = (local, old, new)
    else {
        bail!("symbolic link conflict")
    };
    let data = if local == previous {
        upstream.clone()
    } else if upstream == previous || local == upstream {
        local.clone()
    } else {
        let mut ancestor = NamedTempFile::new()?;
        let mut incoming = NamedTempFile::new()?;
        ancestor.write_all(previous)?;
        incoming.write_all(upstream)?;
        let output = Command::new("git")
            .args(["merge-file", "-p", "--"])
            .args([path, ancestor.path(), incoming.path()])
            .output()?;
        ensure!(
            output.status.success(),
            "content conflict {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    Ok(Content::File(
        data,
        if mode == previous_mode {
            *upstream_mode
        } else {
            *mode
        },
    ))
}

use std::os::unix::{ffi::OsStringExt, fs::MetadataExt};
pub struct Tree {
    base: PathBuf,
    change: Change,
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn missing() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOENT)
}

fn stamp(file: &fs::Metadata) -> (u64, u64, i64, i64) {
    (file.dev(), file.ino(), file.ctime(), file.ctime_nsec())
}

impl Tree {
    fn lower(&self, name: &Path) -> io::Result<Option<fs::Metadata>> {
        for parent in name.ancestors().skip(1) {
            if !metadata(&self.base.join(parent))?.is_some_and(|item| item.is_dir()) {
                return Ok(None);
            }
        }
        metadata(&self.base.join(name))
    }
    fn upper(&self, name: &Path) -> io::Result<PathBuf> {
        let mut target = self.change.directory.clone();
        if let Some(parent) = name.parent() {
            for component in parent.components() {
                target.push(component);
                if metadata(&target)?.is_some_and(|item| !item.is_dir()) {
                    return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
                }
            }
        }
        Ok(self.change.directory.join(name))
    }
    pub fn resolve(&self, name: &Path) -> io::Result<PathBuf> {
        let upper = self.upper(name)?;
        if metadata(&upper)?.is_some() {
            return Ok(upper);
        }
        let item = self.lower(name)?.ok_or_else(missing)?;
        if self
            .change
            .hidden(name, item.is_dir())
            .map_err(io::Error::other)?
        {
            return Err(missing());
        }
        Ok(self.base.join(name))
    }
    pub fn children(&self, name: &Path) -> io::Result<Vec<PathBuf>> {
        let mut names = BTreeSet::new();
        let upper = self.upper(name)?;
        for (directory, attributes) in [
            (self.base.join(name), self.lower(name)?),
            (upper.clone(), metadata(&upper)?),
        ] {
            if !attributes.is_some_and(|item| item.is_dir()) {
                continue;
            }
            for item in fs::read_dir(directory)? {
                let filename = item?.file_name();
                if filename != ".git" && filename != RULES {
                    names.insert(name.join(filename));
                }
            }
        }
        let mut visible = Vec::new();
        for child in names {
            match self.resolve(&child) {
                Ok(_) => visible.push(child),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(visible)
    }
    pub fn prepare(&self, name: &Path) -> io::Result<PathBuf> {
        let target = self.upper(name)?;
        fs::create_dir_all(target.parent().unwrap())?;
        Ok(target)
    }
    pub fn copy(&self, name: &Path) -> io::Result<PathBuf> {
        let source = self.resolve(name)?;
        if source.starts_with(&self.change.directory) {
            return Ok(source);
        }
        let target = self.prepare(name)?;
        let original = source.symlink_metadata()?;
        if original.is_dir() {
            fs::create_dir_all(&target)?
        } else if original.is_symlink() {
            symlink(fs::read_link(source)?, &target)?
        } else {
            let mut temporary = NamedTempFile::new_in(target.parent().unwrap())?;
            io::copy(&mut File::open(&source)?, &mut temporary)?;
            temporary
                .as_file()
                .set_permissions(original.permissions())?;
            if stamp(&source.symlink_metadata()?) != stamp(&original) {
                return Err(io::Error::from_raw_os_error(libc::EAGAIN));
            }
            temporary.persist_noclobber(&target)?;
        }
        Ok(target)
    }
    pub fn prune(&self, name: &Path) -> io::Result<()> {
        let upper = self.upper(name)?;
        let Some(current) = metadata(&upper)? else {
            return Ok(());
        };
        let Some(original) = self.lower(name)? else {
            return Ok(());
        };
        if current.is_dir()
            || current.file_type() != original.file_type()
            || current.len() != original.len()
        {
            return Ok(());
        }
        let lower = self.base.join(name);
        if read(&upper).map_err(io::Error::other)? == read(&lower).map_err(io::Error::other)?
            && metadata(&upper)?.as_ref().map(stamp) == Some(stamp(&current))
            && metadata(&lower)?.as_ref().map(stamp) == Some(stamp(&original))
        {
            fs::remove_file(upper)?;
        }
        Ok(())
    }
    fn exclude(&self, name: &Path) -> Result<()> {
        let Some(first) = self.lower(name)? else {
            return Ok(());
        };
        let directory = first.is_dir();
        if self.change.hidden(name, directory)? {
            return Ok(());
        }
        let parent = name.parent().unwrap();
        let relative = parent.join(RULES);
        let path = self.prepare(&relative)?;
        let mut text = if path.try_exists()? {
            rules_text(&path)?
        } else {
            String::new()
        };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n')
        }
        let filename = name
            .file_name()
            .unwrap()
            .to_str()
            .context("expected UTF-8 filename")?;
        ensure!(
            !filename.contains(['\n', '\r']),
            "unsupported line break in filename"
        );
        text.push('/');
        for character in filename.chars() {
            if "*?[]{}\\ ".contains(character) {
                text.push('\\')
            }
            text.push(character);
        }
        if directory {
            text.push('/');
        }
        text.push('\n');
        replace(&path, text.as_bytes(), 0o644)?;
        Ok(())
    }
    pub fn remove(&self, name: &Path, directory: bool) -> io::Result<()> {
        let source = self.resolve(name)?;
        if source.symlink_metadata()?.is_dir() != directory {
            return Err(io::Error::from_raw_os_error(if directory {
                libc::ENOTDIR
            } else {
                libc::EISDIR
            }));
        }
        if directory && !self.children(name)?.is_empty() {
            return Err(io::Error::from_raw_os_error(libc::ENOTEMPTY));
        }
        self.exclude(name).map_err(io::Error::other)?;
        if source.starts_with(&self.change.directory) {
            if directory {
                let rules = source.join(RULES);
                if rules.is_file() {
                    fs::remove_file(rules)?
                }
                fs::remove_dir(source)?
            } else {
                fs::remove_file(source)?
            }
        }
        Ok(())
    }
    fn materialize(&self, path: &Path, moved: &mut Vec<PathBuf>) -> io::Result<()> {
        if self.copy(path)?.symlink_metadata()?.is_dir() {
            for child in self.children(path)? {
                self.materialize(&child, moved)?
            }
        } else {
            moved.push(path.to_owned())
        }
        Ok(())
    }
    pub fn rename(&self, source: &Path, target: &Path) -> io::Result<Vec<PathBuf>> {
        if target.starts_with(source) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let directory = self.resolve(source)?.symlink_metadata()?.is_dir();
        match self.resolve(target) {
            Ok(existing) => {
                if existing.symlink_metadata()?.is_dir() != directory {
                    return Err(io::Error::from_raw_os_error(if directory {
                        libc::ENOTDIR
                    } else {
                        libc::EISDIR
                    }));
                }
                if directory && !self.children(target)?.is_empty() {
                    return Err(io::Error::from_raw_os_error(libc::ENOTEMPTY));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut moved = Vec::new();
        self.materialize(source, &mut moved)?;
        let destination = self.prepare(target)?;
        self.exclude(source).map_err(io::Error::other)?;
        fs::rename(self.change.directory.join(source), destination)?;
        for name in &mut moved {
            *name = if name == source {
                target.to_owned()
            } else {
                target.join(name.strip_prefix(source).unwrap())
            }
        }
        Ok(moved)
    }
}

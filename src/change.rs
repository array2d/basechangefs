use crate::repository::{RULES, checkout, files, git, head};
use anyhow::{Context, Result, bail, ensure};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::{NamedTempFile, TempDir};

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

#[derive(Default)]
struct Rules(HashMap<PathBuf, Gitignore>);
impl Rules {
    fn load(&mut self, root: &Path, relative: &Path) -> Result<()> {
        let directory = relative.parent().unwrap();
        let text = rules_text(&root.join(relative))?;
        let mut builder = GitignoreBuilder::new(directory);
        for line in text.lines().skip(usize::from(relative == Path::new(RULES))) {
            builder.add_line(Some(relative.to_owned()), line)?;
        }
        self.0.insert(directory.to_owned(), builder.build()?);
        Ok(())
    }
    fn hidden(&self, path: &Path) -> bool {
        for parent in path.parent().unwrap().ancestors() {
            if let Some(rules) = self.0.get(parent) {
                let matched = rules.matched_path_or_any_parents(path, false);
                if !matched.is_none() {
                    return matched.is_ignore();
                }
            }
        }
        false
    }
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

fn merge(ours: &Path, old: &Path, new: &Path) -> Result<Content> {
    let (
        Content::File(local, mode),
        Content::File(previous, previous_mode),
        Content::File(upstream, upstream_mode),
    ) = (read(ours)?, read(old)?, read(new)?)
    else {
        bail!("symbolic link conflict")
    };
    let data = if local == previous {
        upstream
    } else if upstream == previous || local == upstream {
        local
    } else {
        let output = Command::new("git")
            .args(["merge-file", "-p", "--"])
            .args([ours, old, new])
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
            upstream_mode
        } else {
            mode
        },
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
    fn changes(&self) -> Result<(Rules, Vec<PathBuf>)> {
        let mut rules = Rules::default();
        let mut names = Vec::new();
        for name in files(&self.directory)? {
            if name.ends_with(RULES) {
                rules.load(&self.directory, &name)?
            } else {
                names.push(name)
            }
        }
        Ok((rules, names))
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
        let old = checkout(base, &previous)?;
        let new = checkout(base, &next)?;
        let old_files: HashSet<_> = files(old.path())?.into_iter().collect();
        let new_files: HashSet<_> = files(new.path())?.into_iter().collect();
        let (rules, names) = self.changes()?;
        let mut updates = Vec::new();
        for name in names {
            let path = self.directory.join(&name);
            let before = old.path().join(&name);
            let after = new.path().join(&name);
            let local = read(&path)?;
            let existed = old_files.contains(&name);
            let exists = new_files.contains(&name);
            if (existed && local == read(&before)?) || (exists && local == read(&after)?) {
                updates.push((path, None));
                continue;
            }
            if rules.hidden(&name) {
                continue;
            }
            ensure!(
                !name
                    .ancestors()
                    .skip(1)
                    .any(|ancestor| new_files.contains(ancestor))
                    && !new_files
                        .iter()
                        .any(|item| item.starts_with(&name) && item != &name),
                "directory conflict {}",
                name.display()
            );
            ensure!(
                existed == exists,
                "add or delete conflict {}",
                name.display()
            );
            if !existed || read(&before)? == read(&after)? {
                continue;
            }
            let merged = merge(&path, &before, &after)
                .with_context(|| format!("conflict {}", name.display()))?;
            if merged == read(&after)? {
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
    pub fn checkout(self, base: &Path) -> Result<Tree> {
        let (commit, _) = self.configuration()?;
        let snapshot = checkout(base, &commit)?;
        let (rules, names) = self.changes()?;
        let originals: HashSet<_> = files(snapshot.path())?.into_iter().collect();
        let mut tree = Tree {
            entries: BTreeMap::from([(PathBuf::new(), snapshot.path().to_owned())]),
            snapshot,
            change: self,
            rules,
            originals,
        };
        for name in &tree.originals {
            if !tree.rules.hidden(name) {
                insert(&mut tree.entries, name, tree.snapshot.path())?
            }
        }
        for name in names {
            let path = tree.change.directory.join(&name);
            if tree.identical(&name)? {
                fs::remove_file(path)?;
                continue;
            }
            insert(&mut tree.entries, &name, &tree.change.directory)?;
        }
        Ok(tree)
    }
}

fn insert(entries: &mut BTreeMap<PathBuf, PathBuf>, name: &Path, root: &Path) -> Result<()> {
    for parent in name.parent().unwrap().ancestors() {
        let directory = entries
            .entry(parent.to_owned())
            .or_insert_with(|| root.join(parent));
        ensure!(
            directory.symlink_metadata()?.is_dir(),
            "file blocks directory {}",
            parent.display()
        );
    }
    if let Some(previous) = entries.insert(name.to_owned(), root.join(name)) {
        ensure!(
            !previous.symlink_metadata()?.is_dir(),
            "directory blocks file {}",
            name.display()
        );
    }
    Ok(())
}

pub struct Tree {
    pub entries: BTreeMap<PathBuf, PathBuf>,
    snapshot: TempDir,
    change: Change,
    rules: Rules,
    originals: HashSet<PathBuf>,
}

impl Tree {
    fn identical(&self, name: &Path) -> Result<bool> {
        Ok(self.originals.contains(name)
            && read(&self.change.directory.join(name))? == read(&self.snapshot.path().join(name))?)
    }
    pub fn resolve(&self, name: &Path) -> io::Result<&Path> {
        self.entries
            .get(name)
            .map(PathBuf::as_path)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))
    }
    pub fn prepare(&self, name: &Path) -> io::Result<PathBuf> {
        let target = self.change.directory.join(name);
        fs::create_dir_all(target.parent().unwrap())?;
        Ok(target)
    }
    pub fn copy(&mut self, name: &Path) -> io::Result<PathBuf> {
        let source = self.resolve(name)?;
        if source.starts_with(&self.change.directory) {
            return Ok(source.to_owned());
        }
        let target = self.prepare(name)?;
        let metadata = source.symlink_metadata()?;
        if metadata.is_dir() {
            fs::create_dir_all(&target)?
        } else if metadata.is_symlink() {
            symlink(fs::read_link(source)?, &target)?
        } else {
            let mut temporary = NamedTempFile::new_in(target.parent().unwrap())?;
            io::copy(&mut File::open(source)?, &mut temporary)?;
            temporary
                .as_file()
                .set_permissions(metadata.permissions())?;
            temporary.persist_noclobber(&target)?;
        }
        self.entries.insert(name.to_owned(), target.clone());
        Ok(target)
    }
    pub fn prune(&mut self, name: &Path) -> io::Result<()> {
        let entry = self.resolve(name)?;
        if !entry.starts_with(&self.change.directory)
            || entry.symlink_metadata()?.is_dir()
            || !self.identical(name).map_err(io::Error::other)?
        {
            return Ok(());
        }
        fs::remove_file(self.change.directory.join(name))?;
        if self.rules.hidden(name) {
            self.entries.remove(name);
        } else {
            self.entries
                .insert(name.to_owned(), self.snapshot.path().join(name));
        }
        Ok(())
    }
    fn exclude(&mut self, name: &Path) -> Result<()> {
        let directory = self
            .originals
            .iter()
            .any(|item| item != name && item.starts_with(name));
        if !directory && (!self.originals.contains(name) || self.rules.hidden(name)) {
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
        self.rules.load(&self.change.directory, &relative)?;
        Ok(())
    }
    pub fn remove(&mut self, name: &Path, directory: bool) -> io::Result<()> {
        let source = self.resolve(name)?.to_owned();
        if source.symlink_metadata()?.is_dir() != directory {
            return Err(io::Error::from_raw_os_error(if directory {
                libc::ENOTDIR
            } else {
                libc::EISDIR
            }));
        }
        if directory {
            if self.entries.keys().any(|item| item.parent() == Some(name)) {
                return Err(io::Error::from_raw_os_error(libc::ENOTEMPTY));
            }
            let path = self.change.directory.join(name);
            if path.is_dir() && fs::read_dir(&path)?.next().is_none() {
                fs::remove_dir(path)?
            }
        } else {
            self.exclude(name).map_err(io::Error::other)?;
            if source.starts_with(&self.change.directory) {
                fs::remove_file(source)?
            }
        }
        self.entries.remove(name);
        Ok(())
    }
    pub fn rename(&mut self, source: &Path, target: &Path) -> io::Result<Vec<PathBuf>> {
        if target.starts_with(source) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let directory = self.resolve(source)?.symlink_metadata()?.is_dir();
        if let Some(existing) = self.entries.get(target) {
            if existing.symlink_metadata()?.is_dir() != directory {
                return Err(io::Error::from_raw_os_error(if directory {
                    libc::ENOTDIR
                } else {
                    libc::EISDIR
                }));
            }
            if directory
                && self
                    .entries
                    .keys()
                    .any(|item| item.parent() == Some(target))
            {
                return Err(io::Error::from_raw_os_error(libc::ENOTEMPTY));
            }
        }
        let paths: Vec<_> = self
            .entries
            .keys()
            .filter(|item| item.starts_with(source))
            .cloned()
            .collect();
        for path in &paths {
            self.copy(path)?;
        }
        let destination = self.prepare(target)?;
        self.exclude(source).map_err(io::Error::other)?;
        fs::rename(self.change.directory.join(source), destination)?;
        if directory {
            self.rules = self.change.changes().map_err(io::Error::other)?.0;
        }
        let mut moved = Vec::new();
        for old in paths {
            let new = if old == source {
                target.to_owned()
            } else {
                target.join(old.strip_prefix(source).unwrap())
            };
            self.entries.remove(&old);
            self.entries
                .insert(new.clone(), self.change.directory.join(&new));
            moved.push(new);
        }
        Ok(moved)
    }
}

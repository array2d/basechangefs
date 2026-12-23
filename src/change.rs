use crate::repository::{RULES, files, head};
use anyhow::{Context, Result, ensure};
use ignore::gitignore::GitignoreBuilder;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const DEFAULT_PATHS: &str = "base /LICENSE
base /LICENSE.*
base /LICENCE
base /LICENCE.*
base /COPYING
base /COPYING.*
base /NOTICE
base /NOTICE.*
base /COPYRIGHT
base /COPYRIGHT.*
base /AUTHORS
base /AUTHORS.*
";

#[derive(PartialEq)]
enum Layer {
    Base,
    Change,
    Overlay,
}

pub struct Change {
    pub directory: PathBuf,
    _lock: File,
}

fn initialize(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap();
    let mut temporary = NamedTempFile::new_in(parent)?;
    temporary.write_all(data)?;

    temporary.as_file().sync_all()?;
    temporary.persist_noclobber(path)?;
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
    fn layer(&self, name: &Path, directory: bool) -> Result<Layer> {
        for parent in name.parent().into_iter().flat_map(Path::ancestors) {
            let path = self.directory.join(parent).join(RULES);
            if !path.try_exists()? {
                continue;
            }
            let mut builder = GitignoreBuilder::new(parent);
            for (index, line) in rules_text(&path)?
                .lines()
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .enumerate()
            {
                let (layer, pattern) = line.split_once(' ').context("expected layer and path")?;
                if index == 0
                    && parent.as_os_str().is_empty()
                    && layer == "base"
                    && matches!(pattern.len(), 40 | 64)
                    && pattern
                        .bytes()
                        .all(|character| character.is_ascii_hexdigit())
                {
                    continue;
                }
                ensure!(
                    pattern.starts_with('/'),
                    "expected /path in {}",
                    path.display()
                );
                match layer {
                    "base" => builder.add_line(None, pattern)?,
                    "change" => builder.add_line(None, &format!("!{pattern}"))?,
                    _ => anyhow::bail!("unknown layer {layer}"),
                };
            }
            let rules = builder.build()?;
            let matched = rules.matched_path_or_any_parents(name, directory);
            if !matched.is_none() {
                return Ok(if matched.is_ignore() {
                    Layer::Base
                } else {
                    Layer::Change
                });
            }
        }
        Ok(Layer::Overlay)
    }
    pub fn live(self, base: PathBuf) -> Result<Tree> {
        let configuration = self.directory.join(RULES);
        if !configuration.try_exists()? {
            initialize(
                &configuration,
                format!("# This project uses basechangefs to keep local changes separate from upstream.\n# https://github.com/array2d/basechangefs\nbase {}\n{DEFAULT_PATHS}", head(&base)?).as_bytes(),
            )?;
        }
        let tree = Tree { base, change: self };
        for name in files(&tree.change.directory)? {
            if !name.ends_with(RULES) {
                tree.prune(&name)?
            }
        }
        Ok(tree)
    }
}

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
        let local = metadata(&upper)?;
        let directory = match &local {
            Some(item) => item.is_dir(),
            None => self.lower(name)?.ok_or_else(missing)?.is_dir(),
        };
        match self
            .change
            .layer(name, directory)
            .map_err(io::Error::other)?
        {
            Layer::Change => local.map(|_| upper).ok_or_else(missing),
            Layer::Overlay if local.is_some() => Ok(upper),
            _ => {
                if local.is_some() {
                    self.lower(name)?.ok_or_else(missing)?;
                }
                Ok(self.base.join(name))
            }
        }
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
    fn writable(&self, name: &Path, directory: bool) -> io::Result<()> {
        if name.ends_with(RULES)
            || self
                .change
                .layer(name, directory)
                .map_err(io::Error::other)?
                == Layer::Base
        {
            return Err(io::Error::from_raw_os_error(libc::EROFS));
        }
        Ok(())
    }
    pub fn prepare(&self, name: &Path, directory: bool) -> io::Result<PathBuf> {
        self.writable(name, directory)?;
        let target = self.upper(name)?;
        fs::create_dir_all(target.parent().unwrap())?;
        Ok(target)
    }
    pub fn copy(&self, name: &Path) -> io::Result<PathBuf> {
        let source = self.resolve(name)?;
        if source.starts_with(&self.change.directory) {
            return Ok(source);
        }
        let original = source.symlink_metadata()?;
        let target = self.prepare(name, original.is_dir())?;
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
    pub fn overlay(&self, name: &Path) -> io::Result<bool> {
        Ok(self.change.layer(name, false).map_err(io::Error::other)? == Layer::Overlay)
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
            || !self.overlay(name)?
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
    fn editable(&self, name: &Path) -> io::Result<PathBuf> {
        let source = self.resolve(name)?;
        if !source.starts_with(&self.change.directory) {
            return Err(io::Error::from_raw_os_error(libc::EROFS));
        }
        Ok(source)
    }
    pub fn remove(&self, name: &Path, directory: bool) -> io::Result<()> {
        let source = self.editable(name)?;
        if directory {
            fs::remove_dir(source)
        } else {
            fs::remove_file(source)
        }
    }
    pub fn rename(&self, source: &Path, target: &Path) -> io::Result<Vec<PathBuf>> {
        if target.starts_with(source) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let origin = self.editable(source)?;
        let directory = origin.symlink_metadata()?.is_dir();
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
        let moved = if directory {
            let mut moved = Vec::new();
            for relative in files(&origin).map_err(io::Error::other)? {
                self.writable(&source.join(&relative), false)?;
                let destination = target.join(&relative);
                self.writable(&destination, false)?;
                moved.push(destination)
            }
            moved
        } else {
            vec![target.to_owned()]
        };
        let destination = self.prepare(target, directory)?;
        fs::rename(origin, destination)?;
        Ok(moved)
    }
}

use crate::change::Change;
use fuser::*;
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{self, Error, Result},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tempfile::TempDir;

struct View {
    directory: TempDir,
    change: Change,
    paths: HashMap<u64, PathBuf>,
    numbers: HashMap<PathBuf, u64>,
    files: HashMap<u64, File>,
    sequence: u64,
    dirty: bool,
}

pub fn mount(directory: TempDir, change: Change, mount: &Path) -> anyhow::Result<()> {
    let paths = HashMap::from([(1, directory.path().to_owned())]);
    let numbers = HashMap::from([(directory.path().to_owned(), 1)]);
    let view = View {
        directory,
        change,
        paths,
        numbers,
        files: HashMap::new(),
        sequence: 1,
        dirty: false,
    };
    fuser::mount2(
        view,
        mount,
        &[
            MountOption::FSName("basechangefs".into()),
            MountOption::DefaultPermissions,
            MountOption::NoDev,
            MountOption::NoSuid,
        ],
    )?;
    Ok(())
}

fn kind(metadata: &Metadata) -> FileType {
    if metadata.is_dir() {
        FileType::Directory
    } else if metadata.is_symlink() {
        FileType::Symlink
    } else {
        FileType::RegularFile
    }
}

fn attributes(number: u64, metadata: Metadata) -> FileAttr {
    FileAttr {
        ino: number,
        size: metadata.len(),
        blocks: metadata.blocks(),
        atime: metadata.accessed().unwrap(),
        mtime: metadata.modified().unwrap(),
        ctime: SystemTime::UNIX_EPOCH
            + Duration::new(metadata.ctime() as u64, metadata.ctime_nsec() as u32),
        crtime: SystemTime::UNIX_EPOCH,
        kind: kind(&metadata),
        perm: (metadata.mode() & 0o777) as u16,
        nlink: metadata.nlink() as u32,
        uid: metadata.uid(),
        gid: metadata.gid(),
        rdev: 0,
        blksize: metadata.blksize() as u32,
        flags: 0,
    }
}

macro_rules! respond {
    ($reply:ident,$operation:expr,$value:pat=>$success:expr) => {
        match $operation {
            Ok($value) => $success,
            Err(error) => $reply.error(error.raw_os_error().unwrap_or(libc::EIO)),
        }
    };
}

impl View {
    fn path(&self, number: u64) -> Result<&Path> {
        self.paths
            .get(&number)
            .map(PathBuf::as_path)
            .ok_or_else(|| Error::from_raw_os_error(libc::ENOENT))
    }
    fn child(&self, parent: u64, name: &OsStr) -> Result<PathBuf> {
        if name == ".git" || Path::new(name).file_name() != Some(name) {
            return Err(Error::from_raw_os_error(libc::ENOENT));
        }
        Ok(self.path(parent)?.join(name))
    }
    fn remember(&mut self, path: PathBuf) -> Result<FileAttr> {
        let metadata = path.symlink_metadata()?;
        let number = *self.numbers.entry(path.clone()).or_insert_with(|| {
            self.sequence += 1;
            self.paths.insert(self.sequence, path);
            self.sequence
        });
        Ok(attributes(number, metadata))
    }
    fn file(&self, handle: u64) -> Result<&File> {
        self.files
            .get(&handle)
            .ok_or_else(|| Error::from_raw_os_error(libc::EBADF))
    }
    fn persist(&mut self) -> Result<()> {
        if self.dirty {
            self.change.save(self.directory.path()).map_err(|error| {
                eprintln!("{error:#}");
                io::Error::from_raw_os_error(libc::EIO)
            })?;
            self.dirty = false;
        }
        Ok(())
    }
    fn changed(&mut self) -> Result<()> {
        self.dirty = true;
        self.persist()
    }
    fn open_file(&mut self, path: &Path, flags: i32, mode: Option<u32>) -> Result<u64> {
        let access = flags & libc::O_ACCMODE;
        let file = OpenOptions::new()
            .read(access != libc::O_WRONLY)
            .write(access != libc::O_RDONLY || mode.is_some())
            .create_new(mode.is_some())
            .mode(mode.unwrap_or(0) & 0o777)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        self.sequence += 1;
        self.files.insert(self.sequence, file);
        Ok(self.sequence)
    }
    fn remove(&mut self, parent: u64, name: &OsStr, directory: bool) -> Result<()> {
        let path = self.child(parent, name)?;
        if directory {
            fs::remove_dir(&path)?
        } else {
            fs::remove_file(&path)?
        }
        if let Some(removed) = self.numbers.remove(&path) {
            self.paths.remove(&removed);
        }
        self.changed()
    }
    fn move_entry(&mut self, source: PathBuf, target: PathBuf, flags: u32) -> Result<()> {
        match flags {
            0 => {}
            libc::RENAME_NOREPLACE => {
                if target.symlink_metadata().is_ok() {
                    return Err(Error::from_raw_os_error(libc::EEXIST));
                }
            }
            _ => return Err(Error::from_raw_os_error(libc::EINVAL)),
        }
        if source == target {
            return Ok(());
        }
        fs::rename(&source, &target)?;
        if let Some(replaced) = self.numbers.remove(&target) {
            self.paths.remove(&replaced);
        }

        for (number, path) in &mut self.paths {
            if let Ok(relative) = path.strip_prefix(&source) {
                self.numbers.remove(path);
                *path = if relative.as_os_str().is_empty() {
                    target.clone()
                } else {
                    target.join(relative)
                };
                self.numbers.insert(path.clone(), *number);
            }
        }
        self.changed()
    }
    fn list(&mut self, number: u64, offset: i64, reply: &mut ReplyDirectory) -> Result<()> {
        let directory = self.path(number)?.to_owned();
        let parent = if number == 1 {
            1
        } else {
            self.numbers[directory.parent().unwrap()]
        };
        let mut entries = vec![
            (number, FileType::Directory, ".".into()),
            (parent, FileType::Directory, "..".into()),
        ];
        for item in fs::read_dir(directory)? {
            let item = item?;
            if item.file_name() == ".git" {
                continue;
            }
            let entry = self.remember(item.path())?;
            entries.push((entry.ino, entry.kind, item.file_name()));
        }
        entries[2..].sort_by(|left, right| left.2.cmp(&right.2));
        for (index, (inode, kind, name)) in entries.into_iter().enumerate().skip(offset as usize) {
            if reply.add(inode, index as i64 + 1, kind, name) {
                break;
            }
        }
        Ok(())
    }
}
const LIFETIME: Duration = Duration::ZERO;

impl Filesystem for View {
    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        respond!(reply,self.child(parent,name).and_then(|path|self.remember(path)),entry=>reply.entry(&LIFETIME,&entry,0))
    }
    fn getattr(&mut self, _: &Request<'_>, number: u64, handle: Option<u64>, reply: ReplyAttr) {
        let metadata = match handle {
            Some(value) => self.file(value).and_then(File::metadata),
            None => self.path(number).and_then(Path::symlink_metadata),
        };
        respond!(reply,metadata,value=>reply.attr(&LIFETIME,&attributes(number,value)))
    }
    fn readdir(
        &mut self,
        _: &Request<'_>,
        number: u64,
        _: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        respond!(reply,self.list(number,offset,&mut reply),()=>reply.ok())
    }
    fn readlink(&mut self, _: &Request<'_>, number: u64, reply: ReplyData) {
        respond!(reply,self.path(number).and_then(fs::read_link),target=>reply.data(target.as_os_str().as_bytes()))
    }
    fn open(&mut self, _: &Request<'_>, number: u64, flags: i32, reply: ReplyOpen) {
        respond!(reply,self.path(number).map(Path::to_owned).and_then(|path|self.open_file(&path,flags,None)),handle=>reply.opened(handle,0))
    }
    fn read(
        &mut self,
        _: &Request<'_>,
        _: u64,
        handle: u64,
        offset: i64,
        size: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyData,
    ) {
        let mut data = vec![0; size as usize];
        respond!(reply,self.file(handle).and_then(|file|file.read_at(&mut data,offset as u64)),length=>reply.data(&data[..length]))
    }
    fn write(
        &mut self,
        _: &Request<'_>,
        _: u64,
        handle: u64,
        offset: i64,
        data: &[u8],
        _: u32,
        _: i32,
        _: Option<u64>,
        reply: ReplyWrite,
    ) {
        respond!(reply,self.file(handle).and_then(|file|file.write_all_at(data,offset as u64)),()=>{self.dirty=true;reply.written(data.len() as u32)})
    }
    fn flush(&mut self, _: &Request<'_>, _: u64, _: u64, _: u64, reply: ReplyEmpty) {
        respond!(reply,self.persist(),()=>reply.ok())
    }
    fn fsync(&mut self, _: &Request<'_>, _: u64, _: u64, _: bool, reply: ReplyEmpty) {
        respond!(reply,self.persist(),()=>reply.ok())
    }
    fn release(
        &mut self,
        _: &Request<'_>,
        _: u64,
        handle: u64,
        _: i32,
        _: Option<u64>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        self.files.remove(&handle);
        respond!(reply,self.persist(),()=>reply.ok())
    }
    fn destroy(&mut self) {
        self.persist().expect("persist change")
    }
    fn create(
        &mut self,
        _: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        mask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        let result = (|| -> Result<_> {
            let path = self.child(parent, name)?;
            let handle = self.open_file(&path, flags, Some(mode & !mask))?;
            self.changed()?;
            Ok((self.remember(path)?, handle))
        })();
        respond!(reply,result,(entry,handle)=>reply.created(&LIFETIME,&entry,0,handle,0))
    }
    fn mkdir(
        &mut self,
        _: &Request<'_>,
        parent: u64,
        name: &OsStr,
        mode: u32,
        mask: u32,
        reply: ReplyEntry,
    ) {
        let result = self.child(parent, name).and_then(|path| {
            fs::DirBuilder::new()
                .mode(mode & !mask & 0o777)
                .create(&path)?;
            self.remember(path)
        });
        respond!(reply,result,entry=>reply.entry(&LIFETIME,&entry,0))
    }
    fn symlink(
        &mut self,
        _: &Request<'_>,
        parent: u64,
        name: &OsStr,
        target: &Path,
        reply: ReplyEntry,
    ) {
        let result = self.child(parent, name).and_then(|path| {
            symlink(target, &path)?;
            self.changed()?;
            self.remember(path)
        });
        respond!(reply,result,entry=>reply.entry(&LIFETIME,&entry,0))
    }
    fn unlink(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        respond!(reply,self.remove(parent,name,false),()=>reply.ok())
    }
    fn rmdir(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        respond!(reply,self.remove(parent,name,true),()=>reply.ok())
    }
    fn rename(
        &mut self,
        _: &Request<'_>,
        parent: u64,
        name: &OsStr,
        new_parent: u64,
        new_name: &OsStr,
        flags: u32,
        reply: ReplyEmpty,
    ) {
        let result = (|| {
            self.move_entry(
                self.child(parent, name)?,
                self.child(new_parent, new_name)?,
                flags,
            )
        })();
        respond!(reply,result,()=>reply.ok())
    }
    fn setattr(
        &mut self,
        _: &Request<'_>,
        number: u64,
        mode: Option<u32>,
        user: Option<u32>,
        group: Option<u32>,
        size: Option<u64>,
        access: Option<TimeOrNow>,
        modified: Option<TimeOrNow>,
        _: Option<SystemTime>,
        handle: Option<u64>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<u32>,
        reply: ReplyAttr,
    ) {
        let result = (|| -> Result<_> {
            if user.is_some() || group.is_some() {
                return Err(Error::from_raw_os_error(libc::EPERM));
            }
            let opened;
            let file = match handle {
                Some(value) => self.file(value)?,
                None => {
                    opened = OpenOptions::new()
                        .read(size.is_none())
                        .write(size.is_some())
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(self.path(number)?)?;
                    &opened
                }
            };
            if let Some(length) = size {
                file.set_len(length)?;
            }
            if let Some(value) = mode {
                file.set_permissions(Permissions::from_mode(value & 0o777))?;
            }
            let resolve = |time| match time {
                TimeOrNow::Now => SystemTime::now(),
                TimeOrNow::SpecificTime(value) => value,
            };
            let mut times = fs::FileTimes::new();
            if let Some(value) = access {
                times = times.set_accessed(resolve(value))
            }
            if let Some(value) = modified {
                times = times.set_modified(resolve(value))
            }
            file.set_times(times)?;
            let entry = attributes(number, file.metadata()?);
            if size.is_some() || mode.is_some() {
                self.changed()?
            }
            Ok(entry)
        })();
        respond!(reply,result,entry=>reply.attr(&LIFETIME,&entry))
    }
}

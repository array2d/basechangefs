mod change;
mod filesystem;
mod repository;

use anyhow::{Result, bail, ensure};
use change::Change;
use std::{env, fs, path::PathBuf};

fn main() -> Result<()> {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    let [action, base, change, extra @ ..] = arguments.as_slice() else {
        bail!("basechangefs init BASE CHANGE | mount BASE CHANGE MOUNT | rebase BASE CHANGE");
    };
    let base = fs::canonicalize(base)?;
    let change = Change::open(&base, fs::canonicalize(change)?)?;
    match (action.to_str(), extra) {
        (Some("init"), []) => change.initialize(&base),
        (Some("rebase"), []) => change.rebase(&base),
        (Some("mount"), [directory]) => {
            let mount: PathBuf = fs::canonicalize(directory)?;
            ensure!(
                !mount.starts_with(&base)
                    && !mount.starts_with(&change.directory)
                    && fs::read_dir(&mount)?.next().is_none(),
                "use a separate empty mount directory"
            );
            let checkout = change.checkout(&base)?;
            filesystem::mount(checkout, change, &mount)
        }
        _ => bail!("invalid command or argument count"),
    }
}

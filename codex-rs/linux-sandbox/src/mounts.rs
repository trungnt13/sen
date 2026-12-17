//! Ordered Linux mount operations. Sources stay open through planning and
//! verification. Only the launcher renders descriptor numbers into argv.

use crate::bwrap::BwrapArgs;

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

#[derive(Debug)]
pub(crate) enum Source {
    Path(PathBuf),
    Fd(File),
}

#[derive(Debug)]
pub(crate) enum Op {
    Read(Source),
    Write(Source),
    SharedMemory,
    FileMask,
    EmptyFile,
    Tmpfs(Option<u32>),
    Dir(Option<u32>),
    RemountReadOnly,
    Dev,
    Proc,
}

#[derive(Debug)]
pub(crate) struct Mount {
    pub dest: PathBuf,
    pub op: Op,
}

impl Op {
    pub(crate) fn mode(&self) -> Option<u32> {
        match *self {
            Op::Tmpfs(mode) | Op::Dir(mode) => mode,
            Op::FileMask => Some(0),
            _ => None,
        }
    }

    pub fn at(self, dest: impl Into<PathBuf>) -> Mount {
        Mount {
            dest: dest.into(),
            op: self,
        }
    }
}

impl BwrapArgs {
    pub(crate) fn render_mounts(&mut self) -> io::Result<()> {
        for Mount { dest, op } in &self.mounts {
            if !dest.is_absolute() {
                return Err(io::Error::other("relative sandbox mount destination"));
            }
            let args = &mut self.args;
            if let Some(mode) = op.mode() {
                args.extend(["--perms".into(), format!("{mode:03o}").into()]);
            }
            match op {
                Op::Read(source) | Op::Write(source) => {
                    let flag = if matches!(op, Op::Write(_)) {
                        "--bind"
                    } else {
                        "--ro-bind"
                    };
                    match source {
                        Source::Path(path) => args.extend([flag.into(), path.into()]),
                        Source::Fd(file) => {
                            // The plan owns the file until registration completes.
                            args.extend([
                                format!("{flag}-fd").into(),
                                file.as_raw_fd().to_string().into(),
                            ]);
                        }
                    }
                }
                Op::SharedMemory => args.extend(["--bind-try".into(), "/dev/shm".into()]),
                Op::FileMask | Op::EmptyFile => {
                    let file = File::open("/dev/null")?;
                    args.extend(["--ro-bind-data".into(), file.as_raw_fd().to_string().into()]);
                    self.preserved_files.push(file);
                }
                Op::Tmpfs(_) => args.push("--tmpfs".into()),
                Op::Dir(_) => args.push("--dir".into()),
                Op::RemountReadOnly => args.push("--remount-ro".into()),
                Op::Dev => args.push("--dev".into()),
                Op::Proc => args.push("--proc".into()),
            }
            args.push(dest.into());
        }
        Ok(())
    }
}

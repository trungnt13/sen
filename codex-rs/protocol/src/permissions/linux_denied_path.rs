use codex_utils_absolute_path::AbsolutePathBuf;
use std::fs;
use std::io;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// Resolve a literal denial on the execution host, retaining any missing suffix.
/// A cycle has no destination that a mount-based sandbox could protect.
pub fn resolve_denied_path(denied: &Path) -> io::Result<PathBuf> {
    if !denied.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("denied path is not absolute: {}", denied.display()),
        ));
    }
    let mut target = denied.to_owned();
    let mut unresolved_suffix = PathBuf::new();
    let mut active = Vec::new();
    let mut path = PathBuf::new();
    let mut followed_links = 0;
    'links: loop {
        let mut parts = target.components();
        while let Some(part) = parts.next() {
            match part {
                Component::RootDir | Component::Prefix(_) => {
                    path.push(part.as_os_str());
                    continue;
                }
                Component::CurDir => continue,
                Component::ParentDir => {
                    fs::canonicalize(&path)?;
                    path.pop();
                    continue;
                }
                Component::Normal(name) => path.push(name),
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_symlink() => {
                    let next = fs::read_link(&path)?;
                    path.pop();
                    let directory = fs::canonicalize(&path)?;
                    let link = directory.join(part.as_os_str());
                    // Finish each link's target before handling its remaining path. Finding
                    // an active link again is a cycle; finding a completed link is not.
                    if active.iter().any(|(resolving, _)| resolving == &link) {
                        return Err(io::Error::other(format!(
                            "cyclic denied path {}",
                            denied.display()
                        )));
                    }
                    if followed_links == 40 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("too many links in denied path {}", link.display()),
                        ));
                    }
                    followed_links += 1;
                    active.push((link, parts.as_path().to_owned()));
                    target = directory.join(next);
                    path.clear();
                    continue 'links;
                }
                Ok(meta) if meta.is_dir() => continue,
                Ok(_) => {}
                // Keep the unresolved suffix. The mount plan rejects inaccessible paths
                // in a live view.
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    path.pop();
                    unresolved_suffix.push(part.as_os_str());
                }
                Err(err) if absent(&err) => {}
                Err(err) => return Err(err),
            }
            for suffix in std::iter::once(parts.as_path())
                .chain(active.iter().rev().map(|(_, tail)| tail.as_path()))
            {
                if suffix.components().any(|part| part == Component::ParentDir) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cannot resolve parent traversal below an unresolved deny-read target",
                    ));
                }
                unresolved_suffix.push(suffix);
            }
            break 'links;
        }
        let Some((_, remaining)) = active.pop() else {
            break;
        };
        target = remaining;
    }

    let mut ancestor = path.as_path();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(base) => {
                let suffix = path.strip_prefix(ancestor).map_err(io::Error::other)?;
                return AbsolutePathBuf::from_absolute_path_checked(
                    base.join(suffix).join(unresolved_suffix),
                )
                .map(AbsolutePathBuf::into_path_buf);
            }
            Err(err) if absent(&err) => ancestor = ancestor.parent().ok_or(err)?,
            Err(err) if err.kind() == io::ErrorKind::InvalidFilename => {
                // A spelling may exceed PATH_MAX before lookup reaches a missing prefix.
                // Step back only if a shorter lookup proves the prefix is missing.
                ancestor = ancestor
                    .ancestors()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .find_map(|prefix| {
                        fs::symlink_metadata(prefix)
                            .err()
                            .map(|err| absent(&err).then_some(prefix))
                    })
                    .flatten()
                    .and_then(Path::parent)
                    .ok_or(err)?;
            }
            Err(err) => return Err(err),
        }
    }
}

fn absent(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

//! Preserve literal deny paths and resolved targets through mutable aliases.

use codex_utils_absolute_path::AbsolutePathBuf;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protection {
    Subtree,
    Entry,
}

#[derive(Default)]
pub(super) struct SeatbeltDenials {
    pub(super) protected_entries: BTreeSet<AbsolutePathBuf>,
    denials: Vec<SeatbeltDenial>,
}

struct SeatbeltDenial {
    named: AbsolutePathBuf,
    target: Option<AbsolutePathBuf>,
    spellings: BTreeSet<AbsolutePathBuf>,
}

impl SeatbeltDenials {
    pub(super) fn project(paths: Vec<AbsolutePathBuf>) -> io::Result<(Vec<AbsolutePathBuf>, Self)> {
        let mut projection = Self::default();
        let mut denials = BTreeSet::new();
        for path in paths {
            let logical = path.normalize_system_aliases()?;
            let mut spellings = BTreeSet::from([logical.clone()]);
            let mut target = None;
            for (entry, protection) in protected_link_paths(path.into_path_buf())? {
                match protection {
                    Protection::Entry => {
                        projection.protected_entries.insert(entry);
                    }
                    Protection::Subtree => {
                        target = Some(entry.clone());
                        spellings.insert(entry);
                    }
                }
            }
            // Host replacements can stop traversal earlier than the current target.
            for prefix in logical.ancestors() {
                match prefix.canonicalize() {
                    Ok(physical) if physical == prefix => break,
                    Ok(physical) => {
                        let suffix = logical.strip_prefix(prefix).map_err(io::Error::other)?;
                        spellings.insert(AbsolutePathBuf::from_absolute_path(
                            physical.as_path().join(suffix),
                        )?);
                    }
                    Err(err) if absent(&err) => {}
                    Err(err) => return Err(err),
                }
            }
            denials.extend(spellings.iter().cloned());
            projection.denials.push(SeatbeltDenial {
                named: logical,
                target,
                spellings,
            });
        }
        Ok((denials.into_iter().collect(), projection))
    }

    /// Reopen access only if both the grant's configured name and its destination
    /// are strict descendants of the corresponding denial paths.
    pub(super) fn allows_grant(&self, name: &AbsolutePathBuf, target: &AbsolutePathBuf) -> bool {
        self.denials.iter().all(|deny| {
            if name.starts_with(&deny.named) {
                name != &deny.named
                    && deny
                        .target
                        .as_ref()
                        .is_some_and(|parent| target != parent && target.starts_with(parent))
            } else {
                !deny
                    .spellings
                    .iter()
                    .any(|path| name.starts_with(path) || target.starts_with(path))
            }
        })
    }
}

/// Keep each traversed entry stable and retain the whole suffix when a denial is unresolved.
fn protected_link_paths(mut target: PathBuf) -> io::Result<Vec<(AbsolutePathBuf, Protection)>> {
    let mut unresolved_suffix = PathBuf::new();
    let mut active = Vec::new();
    let mut paths = Vec::new();
    let mut traversed_parents = Vec::new();
    let mut path = PathBuf::new();
    let mut terminal = Protection::Subtree;
    let destination = 'links: loop {
        // Components discards a trailing slash or `/.`. Both require a directory even when
        // the last component is another symlink. Retain that requirement in its pending suffix.
        let spelling = target.as_os_str().as_encoded_bytes();
        let requires_directory = spelling.ends_with(b"/") || spelling.ends_with(b"/.");
        let unresolved_tail = |path: &Path| match requires_directory {
            true => path.join("."),
            false => path.to_owned(),
        };
        let mut parts = target.components();
        while let Some(part) = parts.next() {
            match part {
                Component::Prefix(_) | Component::RootDir => {
                    path.push(part.as_os_str());
                    continue;
                }
                Component::CurDir => continue,
                Component::ParentDir => {
                    let directory = AbsolutePathBuf::from_absolute_path(&path)?.canonicalize()?;
                    traversed_parents.push(directory);
                    path.pop();
                    continue;
                }
                Component::Normal(name) => path.push(name),
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    // macOS seals top-level aliases such as /tmp -> /private/tmp. Elsewhere
                    // even a symlink directly under a filesystem root can be user-controlled.
                    {
                        let link = AbsolutePathBuf::from_absolute_path(&path)?;
                        let system_path = link.normalize_system_aliases()?;
                        if system_path != link {
                            target = system_path.as_path().join(unresolved_tail(parts.as_path()));
                            continue 'links;
                        }
                    }
                    let next = fs::read_link(&path)?;
                    path.pop();
                    // Normalize the existing parent's spelling, but protect the link itself.
                    let directory = AbsolutePathBuf::from_absolute_path(&path)?.canonicalize()?;
                    let link = AbsolutePathBuf::from_absolute_path(
                        directory.as_path().join(part.as_os_str()),
                    )?;
                    // Re-entering a link while resolving its target is a cycle, even when that
                    // target adds more components. A later independent use of the link is not.
                    if active.iter().any(|(resolving, _)| resolving == &link) {
                        break 'links None;
                    }
                    if paths.len() == 40 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("too many links in protected path {}", link.display()),
                        ));
                    }
                    active.push((link.clone(), unresolved_tail(parts.as_path())));
                    paths.push((link, Protection::Entry));
                    target = directory.as_path().join(next);
                    path.clear();
                    continue 'links;
                }
                Ok(meta) if meta.is_dir() => continue,
                Ok(_) => {
                    if requires_directory
                        || !parts.as_path().as_os_str().is_empty()
                        || active.iter().any(|(_, tail)| !tail.as_os_str().is_empty())
                    {
                        terminal = Protection::Entry;
                    }
                }
                Err(err) if absent(&err) => {}
                Err(err) => return Err(err),
            }
            // A host can create a missing directory or replace a file with one.
            // Finish this link's target, then each enclosing link's pending suffix.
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
            break 'links Some(path);
        }
        // Finish this link's target before walking the remaining path from its resolved directory.
        let Some((_, remaining)) = active.pop() else {
            break Some(path);
        };
        target = remaining;
    };
    if let Some(path) = destination {
        let physical = physical_path(&AbsolutePathBuf::from_absolute_path(path)?)?;
        if terminal == Protection::Entry {
            paths.push((physical.clone(), Protection::Entry));
        }
        // Join the literal suffix before normalizing so a leading `~` stays literal.
        let denied =
            AbsolutePathBuf::from_absolute_path(physical.as_path().join(unresolved_suffix))?;
        paths.push((denied, Protection::Subtree));
    }
    // A directory traversed by `..` could be replaced with a symlink and redirect the target.
    // Ancestors of an existing carveout, including the metadata link, are already protected.
    for directory in traversed_parents {
        if !paths.iter().any(|(path, _)| path.starts_with(&directory)) {
            paths.push((directory, Protection::Entry));
        }
    }
    Ok(paths)
}

fn absent(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn missing_prefix<'a>(path: &'a Path, err: &io::Error) -> Option<&'a Path> {
    if absent(err) {
        return Some(path);
    }
    if err.kind() != io::ErrorKind::InvalidFilename {
        return None;
    }
    // A full path can exceed PATH_MAX before the kernel reaches a missing directory. Only
    // treat it as missing if a shorter prefix proves it; any other lookup failure stays fatal.
    for prefix in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if let Err(err) = fs::symlink_metadata(prefix) {
            return absent(&err).then_some(prefix);
        }
    }
    None
}

/// A configured writable root can be missing. Resolve its existing prefix for comparison only.
fn physical_path(path: &AbsolutePathBuf) -> io::Result<AbsolutePathBuf> {
    let mut ancestor = path.as_path();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(base) => {
                let suffix = path.strip_prefix(ancestor).map_err(io::Error::other)?;
                return AbsolutePathBuf::from_absolute_path(base.join(suffix));
            }
            Err(err) => {
                ancestor = missing_prefix(ancestor, &err)
                    .and_then(Path::parent)
                    .ok_or(err)?
            }
        }
    }
}

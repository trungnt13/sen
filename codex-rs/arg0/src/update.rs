use std::path::Path;
use std::process::Command;

use codex_install_context::InstallContext;

// The active profile's CODEX_HOME need not be the home that owns the executable.
// A bundled executor belongs to the enclosing CLI or app-server, not a separate install.
struct Package<'a> {
    home: &'a Path,
    release: &'a Path,
    root: &'a Path,
    component: Option<&'static str>,
    entrypoint: &'static str,
}

fn installed_package() -> Option<Package<'static>> {
    let layout = InstallContext::current().package_layout.as_ref()?;
    let release = layout.package_dir.as_path();
    let releases = release.parent()?;
    if !releases.ends_with("releases") {
        return None;
    }
    let root = releases.parent()?;
    let (install, component, entrypoint) = if root.ends_with("app-server") {
        (root.parent()?, Some("app-server"), "bin/codex-app-server")
    } else if root.ends_with("exec-server") {
        (root.parent()?, Some("exec-server"), "bin/codex-exec-server")
    } else {
        (root, None, "bin/codex")
    };
    // An updater that predates the SEN root leaves this executable in the old one.
    // The embedded installer moves that root on the next update.
    ["packages/sen-standalone", "packages/asm-standalone"]
        .iter()
        .any(|name| install.ends_with(name))
        .then_some(Package {
            home: install.parent()?.parent()?,
            root,
            release,
            component,
            entrypoint,
        })
}

pub(super) fn package_command() -> Option<std::path::PathBuf> {
    let package = installed_package()?;
    Some(package.root.join("current").join(package.entrypoint))
}

/// Update only the managed package owning this executable, without restarting it.
pub fn update_current_package() -> anyhow::Result<()> {
    let Some(package) = installed_package() else {
        anyhow::bail!("Not a managed SEN package. Use the SEN installer to install or update.");
    };
    let status = Command::new("/bin/sh")
        .current_dir("/")
        .env("CODEX_HOME", package.home)
        .arg("-c")
        .arg(include_str!("../../../scripts/install/install.sh"))
        .arg("install.sh")
        .args(package.component)
        .arg("--update-current")
        .arg(package.release.join(package.entrypoint))
        .status()?;
    anyhow::ensure!(status.success(), "SEN update failed ({status})");
    Ok(())
}

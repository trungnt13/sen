use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use serde_json::Value;
use serde_json::json;
use std::fs;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;

pub(super) const HOME_DIR: &str = ".sen-home";
const TOKEN_NAME: &str = "antigravity-oauth-token";

pub(super) const LOGIN_DIRS: [(&str, u32); 3] = [
    (HOME_DIR, 0o077),
    (".sen-home/.gemini", 0o022),
    (".sen-home/.gemini/antigravity-cli", 0o022),
];

pub(super) fn clear_stale_login(workspace: &Path) -> Result<()> {
    if !directory_exists(workspace, /*mask*/ 0o077)? {
        return Ok(());
    }
    let mut cli = workspace.to_path_buf();
    for (relative, mask) in LOGIN_DIRS {
        cli = workspace.join(relative);
        if !directory_exists(&cli, mask)? {
            return Ok(());
        }
    }
    remove_file(&cli.join(TOKEN_NAME)).context("removing stale Antigravity login state")
}

pub(super) fn link_native_login(home: &Path) -> Result<PrivateFile> {
    #[cfg(unix)]
    {
        let native_home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .context("Antigravity requires the native login HOME on the SEN host")?;
        let target = native_home.join(".gemini/antigravity-cli").join(TOKEN_NAME);
        let login_error = "SEN needs a file-backed Antigravity login at ~/.gemini/antigravity-cli/antigravity-oauth-token on the SEN host";
        ensure!(
            fs::metadata(&target).context(login_error)?.is_file(),
            "{login_error}"
        );
        let link = home.join(".gemini/antigravity-cli").join(TOKEN_NAME);
        std::os::unix::fs::symlink(target, &link)
            .context("linking the native Antigravity login")?;
        Ok(PrivateFile(link))
    }
    #[cfg(not(unix))]
    {
        let _ = home;
        bail!("Antigravity supports Linux and macOS only")
    }
}

pub(super) fn check_isolated_profile(home: &Path) -> Result<()> {
    let admin = match std::env::consts::OS {
        "macos" => "/Library/Application Support/Antigravity/admin_settings.json",
        "linux" => "/etc/antigravity/admin_settings.json",
        _ => bail!("Antigravity supports Linux and macOS only"),
    };
    ensure!(
        !Path::new(admin).try_exists()?,
        "Antigravity system settings apply outside the isolated SEN profile"
    );
    let gemini = home.join(".gemini");
    let cli = gemini.join("antigravity-cli");
    let settings = read_config(&cli.join("settings.json"))?;
    ensure!(
        settings
            .get("modelProvider")
            .is_none_or(|value| value == "")
            && settings
                .get("useG1Credits")
                .is_none_or(|value| value == false),
        "Antigravity model provider or Google One credit override is present in the SEN profile"
    );
    let config = gemini.join("config");
    let legacy = gemini.join("antigravity");
    for dir in [&gemini, &cli, &config, &legacy] {
        if directory_exists(dir, /*mask*/ 0o022)? {
            let mcp = read_config(&dir.join("mcp_config.json"))?;
            ensure!(
                mcp.is_null() || mcp == json!({}) || mcp == json!({"mcpServers": {}}),
                "Antigravity global MCP is configured in the SEN profile"
            );
            if dir == &cli || dir == &config {
                require_absent(&dir.join("hooks.json"))?;
            }
        }
    }
    Ok(())
}

fn open_owned_file(path: &Path, mask: u32) -> Result<Option<fs::File>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("opening the Antigravity profile"),
    };
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "Invalid Antigravity configuration file");
    check_owner(&metadata, mask)?;
    Ok(Some(file))
}

fn read_config(path: &Path) -> Result<Value> {
    let Some(mut file) = open_owned_file(path, /*mask*/ 0o022)? else {
        return Ok(Value::Null);
    };
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    let content = content.trim_start_matches('\u{feff}').trim();
    if content.is_empty() {
        Ok(Value::Null)
    } else {
        serde_json::from_str(content).context("invalid JSON in the Antigravity profile")
    }
}

pub(super) fn require_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => bail!("Antigravity isolation disallows {}", path.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("checking the private Antigravity profile"),
    }
}

pub(super) fn create_directory(path: &Path, mask: u32) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(/*mode*/ 0o700);
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            ensure!(
                directory_exists(path, mask)?,
                "Antigravity directory no longer exists"
            );
            Ok(())
        }
        Err(error) => Err(error).context("creating a private Antigravity directory"),
    }
}

pub(super) fn directory_exists(path: &Path, mask: u32) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("checking a private Antigravity directory"),
    };
    ensure!(
        metadata.is_dir(),
        "Antigravity expected a private directory"
    );
    check_owner(&metadata, mask)?;
    Ok(true)
}

fn check_owner(metadata: &fs::Metadata, mask: u32) -> Result<()> {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no arguments or failure case.
        ensure!(
            metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & mask == 0,
            "Antigravity profile or workspace permissions are not private"
        );
    }
    #[cfg(not(unix))]
    let _ = (metadata, mask);
    Ok(())
}

fn remove_file(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) struct PrivateFile(PathBuf);

impl PrivateFile {
    pub(super) fn replace(path: PathBuf, content: &[u8]) -> Result<Self> {
        remove_file(&path)?;
        Self::create(path, content)
    }

    fn create(path: PathBuf, content: &[u8]) -> Result<Self> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(/*mode*/ 0o600);
        let mut file = options.open(&path)?;
        let owned = Self(path);
        file.write_all(content)?;
        Ok(owned)
    }
}

impl Drop for PrivateFile {
    fn drop(&mut self) {
        if let Err(error) = remove_file(&self.0) {
            tracing::warn!(%error, "could not remove private Antigravity configuration");
        }
    }
}

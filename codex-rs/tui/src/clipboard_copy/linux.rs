//! Clipboard helpers use trusted installations and exchange content through pipes.

use crate::clipboard_copy::worker::PasteSource;
use crate::clipboard_paste::PasteImageError;
use crate::clipboard_paste::helper_output::capture_command;
use crate::clipboard_paste::helper_output::read_command;
use codex_protocol::user_input::MAX_USER_INPUT_TEXT_CHARS;
use codex_utils_path::linux_system_executable;
use std::io::BufReader;
use std::io::Cursor;
use std::os::unix::fs::OpenOptionsExt as _;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

// An unresponsive desktop must not consume the whole budget before a fallback can run.
const HELPER_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 1);
const TYPE_LIST_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Helper {
    Wayland,
    Xclip,
    Xsel,
}

pub(super) fn copy(
    text: &str,
    selection: PasteSource,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let mut last_error = "install wl-clipboard, xclip, or xsel for this desktop".to_string();
        for helper in helpers(selection) {
            if cancel.is_cancelled() {
                return Err("clipboard writer cancelled".into());
            }
            if helper == Helper::Xsel && text.contains('\0') {
                continue;
            }
            let Some(mut command) = helper.command(selection, Operation::Write) else {
                continue;
            };
            // wl-copy may spool stdin before unlinking it. Own the directory so a timeout
            // during that write cannot leave a named copy behind.
            let temp = if helper == Helper::Wayland {
                let dir = match tempfile::tempdir_in("/dev/shm")
                    .or_else(|_| tempfile::tempdir_in("/tmp"))
                {
                    Ok(dir) => dir,
                    Err(error) => {
                        last_error = format!("could not prepare wl-copy buffer: {error}");
                        continue;
                    }
                };
                command.env("TMPDIR", dir.path());
                Some(dir)
            } else {
                None
            };
            let result = crate::command_output::write_clipboard_command(
                command,
                text,
                Instant::now() + HELPER_TIMEOUT,
                cancel.cancelled(),
            )
            .await;
            drop(temp);
            match result {
                Ok(status) if status.success() => return Ok(()),
                Ok(status) => {
                    last_error = format!(
                        "{} exited with status {status}",
                        helper.name(Operation::Write)
                    )
                }
                Err(error) => last_error = format!("{}: {error}", helper.name(Operation::Write)),
            }
        }
        Err(last_error)
    })
}

pub(crate) fn read_text(selection: PasteSource, deadline: Instant) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let cancel = CancellationToken::new();
    runtime.block_on(async {
        let mut last_error = None;
        let mut attempted = false;
        for helper in helpers(selection) {
            let Some(command) = helper.command(selection, Operation::Text) else {
                continue;
            };
            attempted = true;
            match capture_command(
                command,
                helper_deadline(deadline),
                &cancel,
                (MAX_USER_INPUT_TEXT_CHARS * 4) as u64,
            )
            .await
            {
                Ok(output) if output.status.success() => {
                    return String::from_utf8(output.stdout)
                        .map_err(|_| "clipboard text is not UTF-8".into());
                }
                Ok(output) if helper.is_no_data(&output.stderr) => {}
                Ok(output) => {
                    last_error = Some(format!(
                        "{} could not read clipboard text ({})",
                        helper.name(Operation::Text),
                        output.status,
                    ));
                }
                Err(error) => last_error = Some(error.to_string()),
            }
        }
        if let Some(error) = last_error {
            Err(error)
        } else if attempted {
            Ok(String::new())
        } else {
            Err("clipboard text unavailable; install wl-clipboard, xclip, or xsel".into())
        }
    })
}

#[tracing::instrument(skip_all)]
pub(crate) async fn read_images(
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<impl Iterator<Item = image::DynamicImage> + '_, PasteImageError> {
    let decode_file = |path| {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(&path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > crate::clipboard_paste::MAX_PASTED_IMAGE_BYTES {
            return None;
        }
        let format = image::ImageFormat::from_path(path).ok()?;
        let reader = image::ImageReader::with_format(BufReader::new(file), format);
        crate::image_decode::decode_oriented(reader, image::Limits::default()).ok()
    };
    let remaining_images = move |paths: Vec<std::path::PathBuf>| {
        paths
            .into_iter()
            .take_while(move |_| !cancel.is_cancelled() && Instant::now() < deadline)
            .filter_map(decode_file)
    };
    let mut last_error = PasteImageError::NoImage("no clipboard image offered".into());
    let mut attempted = false;
    let selection = PasteSource::Clipboard;
    for helper in helpers(selection).filter(|helper| *helper != Helper::Xsel) {
        let Some(command) = helper.command(selection, Operation::Types) else {
            continue;
        };
        attempted = true;
        let types = match capture_command(
            command,
            helper_deadline(deadline),
            cancel,
            TYPE_LIST_LIMIT,
        )
        .await
        {
            Ok(output) if output.status.success() => output.stdout,
            Ok(output) if helper.is_no_data(&output.stderr) => continue,
            Ok(output) => {
                last_error = PasteImageError::ImageReadFailed(format!(
                    "{} could not list clipboard formats ({})",
                    helper.name(Operation::Types),
                    output.status,
                ));
                continue;
            }
            Err(error) => {
                if cancel.is_cancelled() || Instant::now() >= deadline {
                    return Err(error);
                }
                last_error = error;
                continue;
            }
        };
        let types = String::from_utf8_lossy(&types);
        let offers = |mime| types.split_whitespace().any(|ty| ty == mime);
        // Prefer all copied images over the clipboard preview.
        if offers("text/uri-list")
            && let Some(command) = helper.command(selection, Operation::Target("text/uri-list"))
            && let Ok(Some(bytes)) =
                read_command(command, helper_deadline(deadline), cancel, TYPE_LIST_LIMIT).await
        {
            let paths = String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(|line| url::Url::parse(line.trim()).ok()?.to_file_path().ok())
                .collect();
            let mut images = remaining_images(paths);
            if let Some(first) = images.next() {
                return Ok(std::iter::once(first).chain(images));
            }
        }
        for (mime, format) in [
            ("image/png", image::ImageFormat::Png),
            ("image/jpeg", image::ImageFormat::Jpeg),
            ("image/webp", image::ImageFormat::WebP),
        ] {
            if !offers(mime) {
                continue;
            }
            let Some(command) = helper.command(selection, Operation::Target(mime)) else {
                continue;
            };
            match read_command(
                command,
                helper_deadline(deadline),
                cancel,
                crate::clipboard_paste::MAX_PASTED_IMAGE_BYTES,
            )
            .await
            {
                Ok(Some(bytes)) => {
                    let reader = image::ImageReader::with_format(Cursor::new(bytes), format);
                    match crate::image_decode::decode_oriented(reader, image::Limits::default()) {
                        Ok(image) => {
                            return Ok(std::iter::once(image).chain(remaining_images(Vec::new())));
                        }
                        Err(error) => {
                            last_error = PasteImageError::ImageReadFailed(error.to_string())
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    if cancel.is_cancelled() || Instant::now() >= deadline {
                        return Err(error);
                    }
                    last_error = error;
                }
            }
        }
    }
    if !attempted {
        // A text-only helper may still fulfill the shortcut's fallback.
        return Err(PasteImageError::NoImage(
            "image paste requires wl-clipboard or xclip".into(),
        ));
    }
    Err(last_error)
}

fn helper_deadline(deadline: Instant) -> Instant {
    deadline.min(Instant::now() + HELPER_TIMEOUT)
}

fn helpers(selection: PasteSource) -> impl Iterator<Item = Helper> {
    let local_primary =
        selection != PasteSource::Primary || crate::terminal_capabilities::local_primary_session();
    let wayland = local_primary
        && std::env::var_os("WAYLAND_SOCKET").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty());
    let x11 = match selection {
        PasteSource::Clipboard => {
            std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty())
        }
        PasteSource::Primary => {
            local_primary && crate::terminal_capabilities::x11_primary_available()
        }
    };
    [
        wayland.then_some(Helper::Wayland),
        x11.then_some(Helper::Xclip),
        x11.then_some(Helper::Xsel),
    ]
    .into_iter()
    .flatten()
}

#[derive(Clone, Copy)]
enum Operation {
    Write,
    Text,
    Types,
    Target(&'static str),
}

impl Helper {
    fn is_no_data(self, stderr: &[u8]) -> bool {
        match self {
            Self::Wayland => {
                stderr == b"Nothing is copied\n"
                    || stderr.starts_with(b"Clipboard content is not available as requested type ")
            }
            Self::Xclip => {
                stderr.starts_with(b"Error: target ") && stderr.ends_with(b" not available\n")
            }
            Self::Xsel => false,
        }
    }

    fn name(self, operation: Operation) -> &'static str {
        match (self, operation) {
            (Self::Wayland, Operation::Write) => "wl-copy",
            (Self::Wayland, _) => "wl-paste",
            (Self::Xclip, _) => "xclip",
            (Self::Xsel, _) => "xsel",
        }
    }

    fn command(self, selection: PasteSource, operation: Operation) -> Option<Command> {
        let executable = linux_system_executable(self.name(operation))?;
        let mut command = Command::new(executable);
        command.current_dir("/").env("LC_ALL", "C");
        let primary = selection == PasteSource::Primary;
        match self {
            Self::Wayland => {
                if primary {
                    command.arg("--primary");
                }
                match operation {
                    Operation::Write => command.args(["--type", "text/plain;charset=utf-8"]),
                    Operation::Text => command.args(["--no-newline", "--type", "text"]),
                    Operation::Types => command.arg("--list-types"),
                    Operation::Target(mime) => command.args(["--no-newline", "--type", mime]),
                };
            }
            Self::Xclip => {
                command.args(["-selection", if primary { "primary" } else { "clipboard" }]);
                match operation {
                    Operation::Write => command.args(["-in", "-silent"]),
                    Operation::Text => command.arg("-out"),
                    Operation::Types => command.args(["-out", "-target", "TARGETS"]),
                    Operation::Target(mime) => command.args(["-out", "-target", mime]),
                };
            }
            Self::Xsel => {
                command.arg(if primary { "--primary" } else { "--clipboard" });
                match operation {
                    Operation::Write => command.arg("--input"),
                    Operation::Text => command.arg("--output"),
                    Operation::Types | Operation::Target(_) => return None,
                };
            }
        }
        Some(command)
    }
}

pub(crate) async fn wayland_primary_supported() -> bool {
    use tokio::io::AsyncReadExt;

    let Some(mut command) = Helper::Wayland.command(PasteSource::Primary, Operation::Types) else {
        return false;
    };
    let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(/*kill_on_drop*/ true)
        .spawn()
    else {
        return false;
    };
    tokio::time::timeout(HELPER_TIMEOUT, async {
        let mut stderr = Vec::new();
        child
            .stderr
            .take()?
            .take(1024)
            .read_to_end(&mut stderr)
            .await
            .ok()?;
        let status = child.wait().await.ok()?;
        // An empty selection still proves that the helper connected to PRIMARY.
        Some(status.success() || stderr == b"Nothing is copied\n")
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

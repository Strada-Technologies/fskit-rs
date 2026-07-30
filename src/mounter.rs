use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use log::{error, info, warn};

use crate::installer::describe_failure;
use crate::{MountOptions, path};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub(super) struct Mounter {
    path: PathBuf,
    device: String,
}

impl Mounter {
    pub(super) fn mount(opts: MountOptions, fs_type: &str) -> Result<Self> {
        if !opts.mount_point.exists() {
            return Err(Error::MountPointMissing);
        }

        if opts.force
            && let Err(err) = unmount(&opts.mount_point)
        {
            warn!(
                "forced unmount of existing mount at {} failed: {err}",
                path!(opts.mount_point)
            );
        }

        let image = PathBuf::from(format!("/tmp/{fs_type}.dmg"));
        if !image.exists() {
            File::create(&image)?;
        }

        let device = attach_image(&image)?;

        if let Err(err) = run_mount(&device, fs_type, &opts.mount_point) {
            let _ = Command::new("hdiutil")
                .args(["detach", "-force", &device])
                .output();
            return Err(err);
        }

        info!(
            "file system mounted - type: {}, mount point: {} ({})",
            fs_type,
            path!(opts.mount_point),
            device
        );

        Ok(Self {
            path: opts.mount_point,
            device,
        })
    }

    pub(super) fn unmount(&self) -> Result<()> {
        // Detach even if unmount fails; a leaked attachment makes the next
        // mount probe fail with "Resource busy".
        let unmounted = unmount(&self.path);
        let detached = detach(&self.device);
        unmounted?;
        detached?;
        info!(
            "file system unmounted - mount point: {} ({})",
            path!(self.path),
            self.device
        );
        Ok(())
    }
}

/// Runs the mount command, polling up to 3s for it to finish.
fn run_mount(device: &str, fs_type: &str, mount_point: &Path) -> Result<()> {
    let args = ["-F", "-t", fs_type, device, path!(mount_point)];
    let mut process = Command::new("mount")
        .args(args)
        .stderr(Stdio::piped())
        .spawn()?;
    let start = Instant::now();
    loop {
        match process.try_wait()? {
            Some(status) => {
                if status.success() {
                    return Ok(());
                }
                let stderr = process.wait_with_output()?.stderr;
                let out = String::from_utf8_lossy(&stderr);
                error!("{out}");
                return if out.contains("is disabled") {
                    Err(Error::ExtensionDisabled)
                } else if out.contains("Probing resource") || out.contains("Loading resource") {
                    if out.contains("Resource busy") {
                        Err(Error::ResourceBusy)
                    } else {
                        Err(Error::NeedReboot)
                    }
                } else if out.contains("Resource busy") {
                    Err(Error::MountPointBusy)
                } else {
                    Err(Error::MountFailed)
                };
            }
            None => {
                if start.elapsed() >= Duration::from_secs(3) {
                    error!("mount command hung, killing process");
                    let _ = process.kill();
                    return Err(Error::NeedReboot);
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn attach_image(image: &Path) -> Result<String> {
    let args = [
        "attach",
        "-imagekey",
        "diskimage-class=CRawDiskImage",
        "-nomount",
        path!(image),
    ];
    let output = Command::new("hdiutil").args(args).output()?;
    if output.status.success() {
        let device = String::from_utf8(output.stdout)
            .map_err(|_| Error::InvalidDevice)?
            .trim()
            .to_string();
        if device.is_empty() {
            Err(Error::InvalidDevice)
        } else {
            Ok(device)
        }
    } else {
        Err(Error::AttachFailed(describe_failure(&output)))
    }
}

fn unmount(path: &PathBuf) -> Result<()> {
    let output = Command::new("umount").arg("-f").arg(path).output()?;
    if output.status.success() {
        return Ok(());
    }
    let failure = describe_failure(&output);
    if failure.contains("not currently mounted") {
        return Ok(());
    }
    Err(Error::UnmountFailed(failure))
}

fn detach(device: &str) -> Result<()> {
    let output = Command::new("hdiutil").args(["detach", device]).output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::DetachFailed(describe_failure(&output)))
    }
}

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error("mount point does not exist")]
    MountPointMissing,

    #[error("invalid device identifier returned by hdiutil")]
    InvalidDevice,

    #[error("failed to attach disk image: {0}")]
    AttachFailed(String),

    #[error("file system extension is disabled")]
    ExtensionDisabled,

    #[error("mount point is already in use")]
    MountPointBusy,

    #[error("file system resource is busy; a stale fskit_agent may still hold it")]
    ResourceBusy,

    #[error("file system extension was updated; reboot the system and try again")]
    NeedReboot,

    #[error("mount request failed")]
    MountFailed,

    #[error("unmount request failed: {0}")]
    UnmountFailed(String),

    #[error("failed to detach disk image: {0}")]
    DetachFailed(String),
}

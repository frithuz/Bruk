//! Bruk's icon on the Bruk folder: the Mac's own folder icon with Bruk's tree on it.
//!
//! First-launch setup puts it on a new `~/Bruk`. A folder anywhere else is one people picked, so
//! it gets the icon only when they turn it on in Settings › Advanced.
//!
//! Whether it's on is read from the folder rather than saved in preferences, so Settings agrees
//! with Finder, where people can take the icon off or paste another. macOS keeps a folder's icon in
//! a hidden file in it, `Icon\r`. Bruk marks the one it makes with an extended attribute: any other
//! icon there is the user's, which setup, turning Bruk's off and a reset all leave alone. Finder
//! makes that file anew for each icon, so the mark goes with Bruk's.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use nsh_core::prelude::*;
use thiserror::Error;

use crate::home::home_root;
use crate::jobs::{flatten_worker_result, run_in_background};

#[derive(Debug, Error)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum FolderIconError {
    #[error("macOS didn't accept it")]
    Refused,
    #[error("Bruk couldn't draw it")]
    Drawing,
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// The icon of the Bruk folder that's open, as Settings shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FolderIcon {
    on: bool,
    /// Being put on or taken off.
    changing: bool,
    /// Why the last change failed.
    error: Option<String>,
}

fn folder_icon() -> Signal<FolderIcon> {
    global::<FolderIcon>()
}

/// Whether folders can have an icon of their own here.
pub fn folder_icon_available() -> bool {
    cfg!(target_os = "macos")
}

/// Whether the Bruk folder has Bruk's icon, as of the last look ([`look_at_folder_icon`]).
pub fn folder_icon_on() -> bool {
    folder_icon().with(|icon| icon.on)
}

/// Why turning Bruk's icon on or off failed, until it's tried again or looked at anew.
pub fn folder_icon_error() -> Option<String> {
    folder_icon().with(|icon| icon.error.clone())
}

/// Looks at which icon the Bruk folder has, which may have changed in Finder.
pub(crate) fn look_at_folder_icon() {
    if !folder_icon().with_untracked(|icon| icon.changing) {
        show_what_the_folder_has(None);
    }
}

fn show_what_the_folder_has(error: Option<String>) {
    let now = FolderIcon {
        on: home_root().is_some_and(|root| platform::has_bruks(&root)),
        changing: false,
        error,
    };
    if folder_icon().with_untracked(|icon| *icon != now) {
        folder_icon().set(now);
    }
}

/// Forgets the icon of the Bruk folder that was open, once a reset has closed it.
pub(crate) fn forget_everything() {
    folder_icon().set(FolderIcon::default());
}

/// Puts Bruk's icon on the Bruk folder, in place of any other, or takes it off.
pub fn toggle_folder_icon() {
    let Some(root) = home_root() else {
        return;
    };
    let before = folder_icon().with_untracked(Clone::clone);
    if before.changing {
        return;
    }
    let on = !before.on;
    folder_icon().set(FolderIcon {
        changing: true,
        error: None,
        ..before
    });
    run_in_background(
        "changing the Bruk folder's icon",
        move || if on { put_on(&root) } else { take_off(&root) },
        move |changed| {
            let error = flatten_worker_result(changed).err().map(|err| {
                log::warn!(target: "bruk::app", "folder_icon.change_failed on={on} err={err}");
                format!("Bruk couldn't change the icon of its folder: {err}.")
            });
            show_what_the_folder_has(error);
        },
    );
}

/// Puts Bruk's icon on the Bruk folder `root` that setup just made, unless it has one already: the
/// folder itself can have been there before.
pub(crate) fn put_on_new_folder(root: &Path) {
    let root = root.to_path_buf();
    run_in_background(
        "putting Bruk's icon on its new folder",
        move || {
            if platform::has_any(&root) {
                return Ok(());
            }
            put_on(&root)
        },
        |put| {
            // The folder works as well without it.
            if let Err(err) = flatten_worker_result(put) {
                log::warn!(target: "bruk::app", "folder_icon.setup_failed err={err}");
            }
            look_at_folder_icon();
        },
    );
}

/// macOS takes one icon change at a time, from any thread.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn put_on(root: &Path) -> Result<(), FolderIconError> {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    platform::put_on(root)
}

/// Takes Bruk's icon off the folder `root`. Leaves any other.
pub(crate) fn take_off(root: &Path) -> Result<(), FolderIconError> {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    if platform::has_bruks(root) {
        platform::clear(root)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr;

    use objc2::AnyThread;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2_app_kit::{
        NSBitmapImageRep, NSDeviceRGBColorSpace, NSGraphicsContext, NSImage, NSImageNameFolder,
        NSWorkspace, NSWorkspaceIconCreationOptions,
    };
    use objc2_foundation::{NSData, NSPoint, NSRect, NSSize, NSString};

    use super::FolderIconError;

    /// The file macOS keeps a folder's own icon in.
    const ICON_FILE: &str = "Icon\r";
    /// The extended attribute on [`ICON_FILE`] that says the icon is Bruk's.
    const MARK: &CStr = c"dev.frithuz.bruk.folder-icon";

    /// The layers of the app icon that go on the folder, back to front.
    const LAYERS: [&[u8]; 2] = [
        include_bytes!("../../../assets/Bruk.icon/Assets/light.svg"),
        include_bytes!("../../../assets/Bruk.icon/Assets/tree.svg"),
    ];
    /// The layers' width and height, as a share of the icon's.
    const LAYERS_SIZE: f64 = 0.62;
    /// Where the middle of the folder's front is, from the bottom of the icon.
    const FRONT_MIDDLE: f64 = 0.434;
    /// Where the middle of what the layers draw is, from the bottom of the layers.
    const DRAWING_MIDDLE: f64 = 0.515;
    /// The sizes drawn, in pixels: each from the folder icon macOS has for that size, rather than
    /// scaled from one.
    const SIZES: [i16; 7] = [16, 32, 64, 128, 256, 512, 1024];

    pub(super) fn has_any(root: &Path) -> bool {
        icon_file(root).symlink_metadata().is_ok()
    }

    pub(super) fn has_bruks(root: &Path) -> bool {
        let Ok(path) = c_path(&icon_file(root)) else {
            return false;
        };
        // SAFETY: both strings end in NUL, and with no buffer it only returns the value's size.
        let size = unsafe {
            libc::getxattr(
                path.as_ptr(),
                MARK.as_ptr(),
                ptr::null_mut(),
                0,
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        size >= 0
    }

    pub(super) fn put_on(root: &Path) -> Result<(), FolderIconError> {
        autoreleasepool(|_| set(root, Some(&*draw()?)))?;
        let marked = mark(&icon_file(root));
        if marked.is_err() {
            // Without its mark it couldn't be told from the user's, or taken off again.
            let _ = clear(root);
        }
        Ok(marked?)
    }

    pub(super) fn clear(root: &Path) -> Result<(), FolderIconError> {
        autoreleasepool(|_| set(root, None))
    }

    fn set(root: &Path, icon: Option<&NSImage>) -> Result<(), FolderIconError> {
        let path = NSString::from_str(&root.to_string_lossy());
        NSWorkspace::sharedWorkspace()
            .setIcon_forFile_options(icon, &path, NSWorkspaceIconCreationOptions::empty())
            .then_some(())
            .ok_or(FolderIconError::Refused)
    }

    fn mark(icon_file: &Path) -> io::Result<()> {
        let path = c_path(icon_file)?;
        let value = b"1";
        // SAFETY: both strings end in NUL, and `value` is as long as it's said to be.
        let result = unsafe {
            libc::setxattr(
                path.as_ptr(),
                MARK.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn icon_file(root: &Path) -> PathBuf {
        root.join(ICON_FILE)
    }

    fn c_path(path: &Path) -> io::Result<CString> {
        Ok(CString::new(path.as_os_str().as_bytes())?)
    }

    /// The Mac's folder icon, in the color its folders have now, with Bruk's tree on its front.
    fn draw() -> Result<Retained<NSImage>, FolderIconError> {
        // SAFETY: `NSImageNameFolder` is an immutable AppKit constant.
        let folder =
            NSImage::imageNamed(unsafe { NSImageNameFolder }).ok_or(FolderIconError::Drawing)?;
        let layers = LAYERS
            .iter()
            .map(|svg| NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(svg)))
            .collect::<Option<Vec<_>>>()
            .ok_or(FolderIconError::Drawing)?;
        let icon = NSImage::initWithSize(NSImage::alloc(), NSSize::new(512.0, 512.0));
        for size in SIZES {
            icon.addRepresentation(&*draw_at(size, &folder, &layers)?);
        }
        Ok(icon)
    }

    fn draw_at(
        pixels: i16,
        folder: &NSImage,
        layers: &[Retained<NSImage>],
    ) -> Result<Retained<NSBitmapImageRep>, FolderIconError> {
        // SAFETY: with no planes given, the bitmap allocates its own; the color space is an
        // immutable AppKit constant.
        let bitmap = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                ptr::null_mut(),
                pixels.into(),
                pixels.into(),
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                0,
                0,
            )
        }
        .ok_or(FolderIconError::Drawing)?;
        let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)
            .ok_or(FolderIconError::Drawing)?;

        let side = f64::from(pixels);
        let layers_side = side * LAYERS_SIZE;
        let on_the_front = square(
            (side - layers_side) / 2.0,
            side * FRONT_MIDDLE - layers_side * DRAWING_MIDDLE,
            layers_side,
        );
        // The current context is this thread's own.
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&context));
        folder.drawInRect(square(0.0, 0.0, side));
        for layer in layers {
            layer.drawInRect(on_the_front);
        }
        NSGraphicsContext::restoreGraphicsState_class();
        Ok(bitmap)
    }

    fn square(x: f64, y: f64, side: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(side, side))
    }

    #[cfg(test)]
    mod tests {
        use tempfile::TempDir;

        use super::super::{put_on, take_off};
        use super::*;

        #[test]
        fn bruks_icon_goes_on_a_folder_and_comes_off_without_a_trace() {
            let temp = TempDir::new().unwrap();
            let root = temp.path();
            assert!(!has_any(root) && !has_bruks(root));

            put_on(root).unwrap();
            assert!(has_any(root) && has_bruks(root));
            // Again, as when the folder color of the Mac changed.
            put_on(root).unwrap();
            assert!(has_bruks(root));

            take_off(root).unwrap();
            assert!(!has_any(root));
            assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
            take_off(root).unwrap();
        }

        #[test]
        fn an_icon_of_the_users_is_told_from_bruks_and_stays() {
            let temp = TempDir::new().unwrap();
            let root = temp.path();
            let theirs =
                NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(LAYERS[1])).unwrap();

            set(root, Some(&theirs)).unwrap();
            assert!(has_any(root) && !has_bruks(root));
            take_off(root).unwrap();
            assert!(has_any(root), "their icon went");

            // Bruk's takes its place when asked to, and theirs Bruk's.
            put_on(root).unwrap();
            assert!(has_bruks(root));
            set(root, Some(&theirs)).unwrap();
            assert!(has_any(root) && !has_bruks(root));
        }

        #[test]
        fn a_folder_that_isnt_there_is_an_error() {
            let temp = TempDir::new().unwrap();
            assert!(put_on(&temp.path().join("gone")).is_err());
        }
    }
}

/// Only macOS gives a folder an icon of its own this way.
#[cfg(not(target_os = "macos"))]
mod platform {
    use std::path::Path;

    use super::FolderIconError;

    pub(super) fn has_any(_root: &Path) -> bool {
        false
    }

    pub(super) fn has_bruks(_root: &Path) -> bool {
        false
    }

    pub(super) fn put_on(_root: &Path) -> Result<(), FolderIconError> {
        Ok(())
    }

    pub(super) fn clear(_root: &Path) -> Result<(), FolderIconError> {
        Ok(())
    }
}

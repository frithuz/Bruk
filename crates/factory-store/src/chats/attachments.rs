//! Files waiting in the chat composer to go with the next message, picked, dropped or pasted.

use factory_chat::{
    CHAT_ATTACHMENT_MAX_BYTES, attachment_mime_type, format_bytes, is_model_image_type,
};
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;

use crate::chats::{chat_registry, chats};
use crate::shell::{set_status_message, shell};

/// A file waiting in the composer to go with the next message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingChatAttachment {
    pub path: std::path::PathBuf,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

impl PendingChatAttachment {
    pub fn is_image(&self) -> bool {
        is_model_image_type(&self.mime_type)
    }
}

/// Files waiting in the composer, in the order they were added.
pub fn chat_pending_attachments() -> Vec<PendingChatAttachment> {
    chats().with(|s| s.chat_pending_attachments.clone())
}

/// Adds files to the next message; reports the ones that can't be attached (folders, missing
/// or too large files). A file already waiting is not added again.
pub fn add_chat_attachments(paths: Vec<std::path::PathBuf>) {
    let mut added = Vec::new();
    let mut problems = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => problems.push(format!("{name} is a folder")),
            Ok(meta) if meta.len() > CHAT_ATTACHMENT_MAX_BYTES => problems.push(format!(
                "{name} is larger than {}",
                format_bytes(CHAT_ATTACHMENT_MAX_BYTES)
            )),
            Ok(meta) => added.push(PendingChatAttachment {
                mime_type: attachment_mime_type(&path).to_owned(),
                size_bytes: meta.len(),
                name,
                path,
            }),
            Err(err) => problems.push(format!("Couldn't read {name}: {err}")),
        }
    }
    batch(|| {
        shell().update(|shell| {
            chats().update(|chats| {
                for attachment in added {
                    if !chats
                        .chat_pending_attachments
                        .iter()
                        .any(|a| a.path == attachment.path)
                    {
                        chats.chat_pending_attachments.push(attachment);
                    }
                }
                shell.status_message = (!problems.is_empty())
                    .then(|| format!("Couldn't attach: {}.", problems.join("; ")));
            })
        })
    });
}

/// Adds files given as `file:` URLs (a drop, a paste from Finder).
pub fn add_chat_attachment_uris(uris: &[String]) {
    let paths: Vec<std::path::PathBuf> = uris.iter().filter_map(|u| file_uri_to_path(u)).collect();
    if !paths.is_empty() {
        add_chat_attachments(paths);
    }
}

/// Attaches pasted bytes (a screenshot) by saving them to a file of their own first. Bytes
/// larger than an attachment may be aren't saved at all.
pub fn add_pasted_chat_attachment(name: &str, data: &[u8]) {
    let Some(dir) = pasted_attachments_dir() else {
        set_status_message("Open a Bruk folder to paste attachments.".to_owned());
        return;
    };
    let now = current_unix_seconds();
    let waiting: Vec<std::path::PathBuf> = chats().with_untracked(|s| {
        s.chat_pending_attachments
            .iter()
            .map(|a| a.path.clone())
            .collect()
    });
    remove_stale_pasted_attachments(&dir, now, &waiting);
    let seq = chat_registry()
        .lock()
        .map(|mut reg| {
            reg.seq += 1;
            reg.seq
        })
        .unwrap_or(0);
    let path = match save_pasted_attachment(&dir, name, data, now, seq) {
        Ok(path) => path,
        Err(message) => {
            set_status_message(message);
            return;
        }
    };
    add_chat_attachments(vec![path.clone()]);
    // One that couldn't be attached after all isn't kept.
    if !chats().with_untracked(|s| s.chat_pending_attachments.iter().any(|a| a.path == path)) {
        remove_pasted_attachment(&dir, &path);
    }
}

/// Where pasted bytes wait as files until the message they go with copies them into its chat.
pub(crate) fn pasted_attachments_dir() -> Option<std::path::PathBuf> {
    crate::home::home_root()
        .map(|root| root.join(".pasted"))
        .filter(|dir| !dir.is_symlink())
}

/// How long a pasted file no message took is kept: a paste left in the composer, or one from
/// a Bruk that quit before sending it.
pub(crate) const PASTED_ATTACHMENT_MAX_AGE_SECS: i64 = 24 * 60 * 60;

/// Saves pasted bytes as `dir/<now>-<seq>/<name>` (a folder of its own keeps the file's name,
/// which the chat shows), unless there are more of them than an attachment may have.
/// If a previous paste has that name already, add the first free numeric suffix.
pub(crate) fn save_pasted_attachment(
    dir: &std::path::Path,
    name: &str,
    data: &[u8],
    now: i64,
    seq: u64,
) -> Result<std::path::PathBuf, String> {
    let name = std::path::Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "pasted".to_owned());
    if data.len() as u64 > CHAT_ATTACHMENT_MAX_BYTES {
        return Err(format!(
            "Couldn't attach: the pasted {name} is larger than {}.",
            format_bytes(CHAT_ATTACHMENT_MAX_BYTES)
        ));
    }
    let failed = |err: std::io::Error| format!("Couldn't attach the pasted {name}: {err}");
    std::fs::create_dir_all(dir).map_err(failed)?;
    // The folder is this Bruk's only when this is the call that makes it: another Bruk that
    // pasted in the same second may be using one of the same name, and deletes it once its
    // message has taken the file.
    let mut taken = 0;
    let folder = loop {
        let folder = match taken {
            0 => dir.join(format!("{now}-{seq}")),
            n => dir.join(format!("{now}-{seq}-{n}")),
        };
        match std::fs::create_dir(&folder) {
            Ok(()) => break folder,
            Err(err)
                if err.kind() == std::io::ErrorKind::AlreadyExists
                    && taken < PASTED_ATTACHMENT_MAX_TAKEN_FOLDERS =>
            {
                taken += 1;
            }
            Err(err) => return Err(failed(err)),
        }
    };
    let path = folder.join(&name);
    std::fs::write(&path, data).map_err(|err| {
        let _ = std::fs::remove_dir_all(&folder);
        failed(err)
    })?;
    Ok(path)
}

/// How many folders of the same `<now>-<seq>` a paste passes over, taken by other Bruks, before it
/// gives up rather than look further.
const PASTED_ATTACHMENT_MAX_TAKEN_FOLDERS: u32 = 1000;

/// Deletes a pasted file once nothing needs it (taken out of the composer, or copied into its
/// chat), with the folder it was saved in. Files anywhere else are left alone.
pub(crate) fn remove_pasted_attachment(dir: &std::path::Path, path: &std::path::Path) {
    if !dir.is_symlink()
        && let Some(folder) = path.parent()
        && folder.parent() == Some(dir)
        && let Err(err) = std::fs::remove_dir_all(folder)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!(
            target: "bruk::chat",
            "chat.pasted_attachment.remove_failed path={} err={err}",
            folder.display()
        );
    }
}

/// Deletes the pasted files saved more than a day before `now`, except those in `waiting`.
pub(crate) fn remove_stale_pasted_attachments(
    dir: &std::path::Path,
    now: i64,
    waiting: &[std::path::PathBuf],
) {
    if dir.is_symlink() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let folder = entry.path();
        let saved_at = entry
            .file_name()
            .to_str()
            .and_then(|name| name.split_once('-'))
            .and_then(|(saved_at, _)| saved_at.parse::<i64>().ok());
        let stale = saved_at.is_some_and(|at| now - at > PASTED_ATTACHMENT_MAX_AGE_SECS);
        if stale && !waiting.iter().any(|path| path.starts_with(&folder)) {
            let _ = std::fs::remove_dir_all(&folder);
        }
    }
}

pub fn remove_chat_attachment(path: &std::path::Path) {
    chats().update(|s| s.chat_pending_attachments.retain(|a| a.path != path));
    if let Some(dir) = pasted_attachments_dir() {
        remove_pasted_attachment(&dir, path);
    }
}

/// The local path of a `file:` URL (percent-decoded); `None` for other URLs.
pub fn file_uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file://localhost/path` and `file:///path` both name `/path`.
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2]))
        {
            decoded.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded)
        .ok()
        .map(std::path::PathBuf::from)
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

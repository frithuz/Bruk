//! Files a user attaches to a chat message: screenshots, logs, PDFs, any binary.
//!
//! An attachment is copied into the chat's runtime folder (`<chat>/attachments/`) when its
//! message is sent, so the agent reads a copy that stays put for the chat's life, and is
//! deleted with the chat. The agent gets each attachment as prompt content (an image inline
//! where the agent takes images, a small text file's contents, or else a link to the file),
//! and every attachment is also listed in the message with its path, so the agent can read it
//! with its own tools (a PDF, a log, an image too large to inline) or copy it into the project.

use std::{
    collections::BTreeSet,
    fs, io,
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The folder inside a chat's runtime folder that holds its attachments.
pub const CHAT_ATTACHMENTS_DIR: &str = "attachments";

/// The profile owns `chats/<id>/<child>`. A link at any of those levels would
/// let a saved chat read, write or remove a different profile's files.
pub(crate) fn check_chat_subdirectory(dir: &Path) -> Result<(), String> {
    for path in dir.ancestors().take(3) {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            _ => return Err("The chat needs private folders inside this Bruk profile.".into()),
        }
    }
    Ok(())
}

/// The largest file that can be attached.
pub const CHAT_ATTACHMENT_MAX_BYTES: u64 = 100 * 1024 * 1024;
/// The largest image sent to the model inline (Claude's API, the strictest, caps an image at
/// 5 MB of base64); larger ones are passed by path only.
pub const INLINE_IMAGE_MAX_BYTES: u64 = 3_750_000;
/// The largest text file whose contents an agent module gets inline; larger ones are passed
/// by link and path only.
pub const INLINE_TEXT_MAX_BYTES: u64 = 64 * 1024;
/// The longest file name macOS and most other file systems take, in bytes.
const MAX_FILE_NAME_BYTES: usize = 255;
/// Room a copy's name keeps for the `-N` [`unique_path`] adds when its name is taken.
const UNIQUE_SUFFIX_BYTES: usize = 8;

/// A file attached to a user message, as stored with the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAttachment {
    /// The file's name as the user attached it (`screenshot.png`).
    pub name: String,
    /// The chat's own copy of the file.
    pub path: PathBuf,
    /// Its MIME type by name (`image/png`); `application/octet-stream` when unknown.
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: u64,
}

impl ChatAttachment {
    /// An image type the providers can show the model (PNG, JPEG, GIF, WebP).
    pub fn is_image(&self) -> bool {
        is_model_image_type(&self.mime_type)
    }

    /// An image small enough to send the model inline.
    pub(crate) fn is_inline_image(&self) -> bool {
        self.is_image() && self.size_bytes <= INLINE_IMAGE_MAX_BYTES
    }

    /// The file's contents, when it is small enough to pass inline and reads as text (UTF-8,
    /// no NUL bytes). Reads the file, so the attachment must be staged.
    pub(crate) fn inline_text(&self) -> Option<String> {
        if self.is_image() || self.size_bytes > INLINE_TEXT_MAX_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        fs::File::open(&self.path)
            .ok()?
            .take(INLINE_TEXT_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > INLINE_TEXT_MAX_BYTES || bytes.contains(&0) {
            return None;
        }
        String::from_utf8(bytes).ok()
    }
}

/// A file to attach: where it is now and the copy the chat keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatAttachmentUpload {
    pub source: PathBuf,
    pub attachment: ChatAttachment,
}

/// Whether models take images of `mime_type` directly.
pub fn is_model_image_type(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// The MIME type of a file by its extension; `application/octet-stream` when unknown.
pub fn attachment_mime_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "tif" | "tiff" => "image/tiff",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "json" => "application/json",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" => "text/plain",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// Checks the files to attach and picks where the chat keeps each copy (inside
/// `chat_dir/attachments`, under its own name, numbered when the name is taken). Nothing is
/// copied yet ([`stage_chat_attachments`]).
pub fn plan_chat_attachments(
    chat_dir: &Path,
    sources: &[PathBuf],
) -> Result<Vec<ChatAttachmentUpload>, String> {
    let dir = chat_dir.join(CHAT_ATTACHMENTS_DIR);
    check_chat_subdirectory(&dir)?;
    let mut taken = BTreeSet::new();
    let mut uploads = Vec::with_capacity(sources.len());
    for source in sources {
        let name = display_name(source);
        let meta = fs::metadata(source).map_err(|err| format!("Couldn't read {name}: {err}"))?;
        if !meta.is_file() {
            return Err(format!("{name} is a folder; attach the files inside it"));
        }
        if meta.len() > CHAT_ATTACHMENT_MAX_BYTES {
            return Err(too_large(&name, meta.len()));
        }
        let path = unique_path(&dir, &safe_file_name(&name), &mut taken);
        uploads.push(ChatAttachmentUpload {
            source: source.clone(),
            attachment: ChatAttachment {
                mime_type: attachment_mime_type(Path::new(&name)).to_owned(),
                name,
                path,
                size_bytes: meta.len(),
            },
        });
    }
    Ok(uploads)
}

fn too_large(name: &str, bytes: u64) -> String {
    format!(
        "{name} is {}; attachments can be up to {}",
        format_bytes(bytes),
        format_bytes(CHAT_ATTACHMENT_MAX_BYTES)
    )
}

/// Copies each attachment to the chat's folder (skipping ones already there). A file that grew
/// past [`CHAT_ATTACHMENT_MAX_BYTES`] since it was checked isn't copied.
pub(crate) fn stage_chat_attachments(
    chat_dir: &Path,
    uploads: &[ChatAttachmentUpload],
) -> Result<(), String> {
    let dir = chat_dir.join(CHAT_ATTACHMENTS_DIR);
    check_chat_subdirectory(&dir)?;
    for upload in uploads {
        let target = &upload.attachment.path;
        if target.parent() != Some(dir.as_path()) || target.file_name().is_none() {
            return Err("That attachment belongs to a different chat.".into());
        }
        if let Ok(meta) = fs::symlink_metadata(target) {
            if !meta.is_file() {
                return Err("The saved attachment must be a regular file.".into());
            }
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
                return Err("The saved attachment must belong only to this chat.".into());
            }
            continue;
        }
        fs::create_dir_all(&dir)
            .map_err(|err| format!("Couldn't create {}: {err}", dir.display()))?;
        copy_attachment(&upload.source, target, &upload.attachment.name)?;
    }
    Ok(())
}

/// Copies `source` to `target`, reading no more of it than an attachment may have, so the
/// limit holds for what is copied and not only for what was checked. Nothing is left at
/// `target` when it fails.
fn copy_attachment(source: &Path, target: &Path, name: &str) -> Result<(), String> {
    let couldnt = |err: io::Error| format!("Couldn't attach {name}: {err}");
    let mut file = fs::File::open(source).map_err(couldnt)?;
    let meta = file.metadata().map_err(couldnt)?;
    if !meta.is_file() {
        return Err(format!("{name} is a folder; attach the files inside it"));
    }
    if meta.len() > CHAT_ATTACHMENT_MAX_BYTES {
        return Err(too_large(name, meta.len()));
    }
    // Clean up only a file we created. A collision can be a dangling link.
    let mut out = fs::File::create_new(target).map_err(couldnt)?;
    let copied = io::copy(
        &mut (&mut file).take(CHAT_ATTACHMENT_MAX_BYTES + 1),
        &mut out,
    );
    match copied {
        Ok(bytes) if bytes <= CHAT_ATTACHMENT_MAX_BYTES => Ok(()),
        Ok(bytes) => {
            let _ = fs::remove_file(target);
            Err(too_large(name, bytes))
        }
        Err(err) => {
            let _ = fs::remove_file(target);
            Err(couldnt(err))
        }
    }
}

/// The message as the agent gets it: the user's text, then a list of what is attached and
/// where to read it.
pub(crate) fn prompt_with_attachments(prompt: &str, attachments: &[ChatAttachment]) -> String {
    if attachments.is_empty() {
        return prompt.to_owned();
    }
    let mut text = prompt.trim_end().to_owned();
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(if attachments.len() == 1 {
        "I attached a file. Read it from this path:"
    } else {
        "I attached files. Read them from these paths:"
    });
    for attachment in attachments {
        text.push_str(&format!(
            "\n- {} ({}, {})",
            attachment.path.display(),
            attachment.mime_type,
            format_bytes(attachment.size_bytes)
        ));
    }
    text
}

/// "812 B", "14 KB", "2.4 MB".
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < MB {
        format!("{:.0} KB", value / KB)
    } else if value < MB * 10.0 {
        format!("{:.1} MB", value / MB)
    } else {
        format!("{:.0} MB", value / MB)
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "file".to_owned())
}

/// A name that is safe as one path component, short enough for the file system with the
/// number [`unique_path`] may add. A long name loses the end of its stem, keeping its
/// extension, and is cut between characters.
fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.');
    if cleaned.is_empty() {
        return "file".to_owned();
    }
    let max = MAX_FILE_NAME_BYTES - UNIQUE_SUFFIX_BYTES;
    if cleaned.len() <= max {
        return cleaned.to_owned();
    }
    let (stem, extension) = split_extension(cleaned);
    // An extension too long to be one is cut with the rest.
    let (stem, extension) = if extension.len() <= max / 2 {
        (stem, extension)
    } else {
        (cleaned, "")
    };
    let mut cut = max - extension.len();
    while !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{extension}", &stem[..cut])
}

/// `name` split before its last `.`, unless that starts it.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    }
}

/// `dir/name`, or `dir/name-2.ext`, `-3`, … when a file of that name exists or this batch
/// already took it.
fn unique_path(dir: &Path, name: &str, taken: &mut BTreeSet<String>) -> PathBuf {
    let (stem, extension) = split_extension(name);
    let mut candidate = name.to_owned();
    let mut n = 2;
    while taken.contains(&candidate) || fs::symlink_metadata(dir.join(&candidate)).is_ok() {
        candidate = format!("{stem}-{n}{extension}");
        n += 1;
    }
    taken.insert(candidate.clone());
    dir.join(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn plans_copies_under_unique_names_and_rejects_folders_and_missing_files() {
        let temp = TempDir::new().unwrap();
        let a = temp.path().join("one").join("shot.png");
        let b = temp.path().join("two").join("shot.png");
        for path in [&a, &b] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"png").unwrap();
        }
        let chat = temp.path().join("chat");
        fs::create_dir_all(chat.join(CHAT_ATTACHMENTS_DIR)).unwrap();
        fs::write(chat.join(CHAT_ATTACHMENTS_DIR).join("shot.png"), b"old").unwrap();

        let uploads = plan_chat_attachments(&chat, &[a.clone(), b.clone()]).unwrap();
        let names: Vec<_> = uploads
            .iter()
            .map(|u| {
                u.attachment
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["shot-2.png", "shot-3.png"]);
        assert_eq!(uploads[0].attachment.name, "shot.png");
        assert_eq!(uploads[0].attachment.mime_type, "image/png");
        assert_eq!(uploads[0].attachment.size_bytes, 3);
        assert!(uploads[0].attachment.is_image());

        stage_chat_attachments(&chat, &uploads).unwrap();
        assert_eq!(fs::read(&uploads[1].attachment.path).unwrap(), b"png");

        assert!(
            plan_chat_attachments(&chat, &[temp.path().join("one")])
                .unwrap_err()
                .contains("folder")
        );
        assert!(plan_chat_attachments(&chat, &[temp.path().join("nope.txt")]).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn attachments_stay_inside_their_chat_even_if_a_path_changes_after_planning() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let chat = temp.path().join("chats/one");
        let other = temp.path().join("chats/two");
        let dir = chat.join(CHAT_ATTACHMENTS_DIR);
        let source = temp.path().join("note");
        fs::write(&source, b"one").unwrap();
        fs::create_dir_all(&chat).unwrap();
        fs::create_dir_all(&other).unwrap();
        let plan = || plan_chat_attachments(&chat, std::slice::from_ref(&source));
        let uploads = plan().unwrap();
        assert!(stage_chat_attachments(&other, &uploads).is_err());
        symlink(&other, &dir).unwrap();
        assert!(plan().is_err());
        assert!(stage_chat_attachments(&chat, &uploads).is_err());
        fs::remove_file(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        let outside = other.join("note");
        symlink(&outside, dir.join("note")).unwrap();
        assert!(stage_chat_attachments(&chat, &uploads).is_err());
        assert!(!outside.exists());
        assert!(plan().unwrap()[0].attachment.path.ends_with("note-2"));
        fs::write(&outside, b"two").unwrap();
        fs::remove_file(dir.join("note")).unwrap();
        fs::hard_link(&outside, dir.join("note")).unwrap();
        assert!(stage_chat_attachments(&chat, &uploads).is_err());
        assert_eq!(fs::read(outside).unwrap(), b"two");
    }

    #[test]
    fn prompts_list_attachments() {
        let temp = TempDir::new().unwrap();
        let image = temp.path().join("a.png");
        fs::write(&image, [1u8, 2, 3]).unwrap();
        let attachments = vec![
            ChatAttachment {
                name: "a.png".to_owned(),
                path: image.clone(),
                mime_type: "image/png".to_owned(),
                size_bytes: 3,
            },
            ChatAttachment {
                name: "log.txt".to_owned(),
                path: temp.path().join("log.txt"),
                mime_type: "text/plain".to_owned(),
                size_bytes: 2048,
            },
        ];
        let prompt = prompt_with_attachments("What broke?", &attachments);
        assert!(
            prompt.starts_with("What broke?\n\nI attached files."),
            "{prompt}"
        );
        assert!(prompt.contains(&format!("- {} (image/png, 3 B)", image.display())));
        assert!(prompt.contains("(text/plain, 2 KB)"));
        assert_eq!(prompt_with_attachments("Hi", &[]), "Hi");
    }

    #[test]
    fn only_small_text_files_are_read_inline() {
        let temp = TempDir::new().unwrap();
        let attachment = |name: &str, mime: &str, bytes: &[u8]| {
            let path = temp.path().join(name);
            fs::write(&path, bytes).unwrap();
            ChatAttachment {
                name: name.to_owned(),
                path,
                mime_type: mime.to_owned(),
                size_bytes: bytes.len() as u64,
            }
        };
        let log = attachment("build.log", "text/plain", b"error: nope\n");
        assert_eq!(log.inline_text().as_deref(), Some("error: nope\n"));
        // Source files have no MIME type of their own; their contents say they're text.
        let code = attachment("main.rs", "application/octet-stream", b"fn main() {}\n");
        assert_eq!(code.inline_text().as_deref(), Some("fn main() {}\n"));

        let big = vec![b'a'; INLINE_TEXT_MAX_BYTES as usize + 1];
        for not_text in [
            attachment("huge.log", "text/plain", &big),
            attachment("blob.bin", "application/octet-stream", b"a\0b"),
            attachment("old.txt", "text/plain", b"caf\xe9"),
            attachment("shot.png", "image/png", b"png"),
        ] {
            assert_eq!(not_text.inline_text(), None, "{}", not_text.name);
        }
        let missing = ChatAttachment {
            path: temp.path().join("gone.txt"),
            ..log
        };
        assert_eq!(missing.inline_text(), None);
    }

    #[test]
    fn file_names_stay_one_path_component() {
        assert_eq!(safe_file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_file_name(".hidden"), "hidden");
        assert_eq!(safe_file_name("   "), "file");
        assert_eq!(format_bytes(5 * 1024 * 1024 + 300_000), "5.3 MB");
    }

    #[test]
    fn long_file_names_are_cut_between_characters_with_room_for_a_number() {
        let max = MAX_FILE_NAME_BYTES - UNIQUE_SUFFIX_BYTES;
        let short = format!("{}.png", "a".repeat(max - 4));
        assert_eq!(safe_file_name(&short), short);

        let long = safe_file_name(&format!("{}.png", "a".repeat(300)));
        assert_eq!(long.len(), max);
        assert!(long.ends_with("aa.png"), "{long}");
        // Two bytes a character: the cut can't fall inside one.
        let accented = safe_file_name(&format!("{}.txt", "é".repeat(200)));
        assert!(accented.len() <= max, "{}", accented.len());
        assert!(accented.ends_with("é.txt"), "{accented}");
        // An "extension" that long is just more name.
        let dotted = safe_file_name(&format!("x.{}", "y".repeat(300)));
        assert_eq!(dotted.len(), max);
        assert!(dotted.starts_with("x.yyy"), "{dotted}");

        // A taken name's number still fits.
        let temp = TempDir::new().unwrap();
        let mut taken = BTreeSet::from([long.clone()]);
        let numbered = unique_path(temp.path(), &long, &mut taken);
        let numbered = numbered.file_name().unwrap().to_string_lossy().into_owned();
        assert!(numbered.ends_with("a-2.png"), "{numbered}");
        assert!(numbered.len() <= MAX_FILE_NAME_BYTES);
    }

    #[test]
    fn a_file_that_grew_past_the_limit_after_it_was_checked_is_not_copied() {
        let temp = TempDir::new().unwrap();
        let source = temp.path().join("dump.bin");
        fs::write(&source, b"small").unwrap();
        let chat = temp.path().join("chat");
        let uploads = plan_chat_attachments(&chat, std::slice::from_ref(&source)).unwrap();

        // It grows before the message is sent (sparse, so this is quick).
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_len(CHAT_ATTACHMENT_MAX_BYTES + 1)
            .unwrap();
        let err = stage_chat_attachments(&chat, &uploads).unwrap_err();
        assert!(err.contains("attachments can be up to 100 MB"), "{err}");
        assert!(!uploads[0].attachment.path.exists());

        // Back within the limit, it copies.
        fs::write(&source, b"small again").unwrap();
        stage_chat_attachments(&chat, &uploads).unwrap();
        assert_eq!(
            fs::read(&uploads[0].attachment.path).unwrap(),
            b"small again"
        );
    }
}

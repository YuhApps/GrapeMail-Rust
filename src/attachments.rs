use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    read::DecoderReader,
};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSModalResponseOK, NSOpenPanel, NSSavePanel};
use objc2_foundation::NSString;

pub const MAX_BYTES: u64 = 25_000_000;
pub const SIZE_ERROR: &str = "Attachments must total 25 MB or less.";

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub struct FileAttachment {
    pub name: String,
    pub mime: String,
    #[serde(with = "attachment_base64")]
    pub bytes: Arc<[u8]>,
}

mod attachment_base64 {
    use super::*;
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Arc<[u8]>, D::Error> {
        URL_SAFE_NO_PAD
            .decode(String::deserialize(deserializer)?)
            .map(Arc::from)
            .map_err(D::Error::custom)
    }
}

pub fn open_files() -> Vec<PathBuf> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Vec::new();
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(true);
    if panel.runModal() != NSModalResponseOK {
        return Vec::new();
    }
    panel
        .URLs()
        .iter()
        .filter_map(|url| url.path().map(|path| PathBuf::from(path.to_string())))
        .collect()
}

pub fn save_destination(name: &str) -> Option<PathBuf> {
    let mtm = MainThreadMarker::new()?;
    let panel = NSSavePanel::savePanel(mtm);
    let name = safe_name(name);
    panel.setNameFieldStringValue(&NSString::from_str(&name));
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    panel
        .URL()?
        .path()
        .map(|path| PathBuf::from(path.to_string()))
}

pub fn save_folder() -> Option<PathBuf> {
    let panel = NSOpenPanel::openPanel(MainThreadMarker::new()?);
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(true);
    panel.setPrompt(Some(&NSString::from_str("Download Here")));
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    panel
        .URL()?
        .path()
        .map(|path| PathBuf::from(path.to_string()))
}

pub fn safe_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let name: String = name.chars().filter(|ch| !ch.is_control()).collect();
    if name.is_empty() || name == "." || name == ".." {
        "Attachment".into()
    } else {
        name
    }
}

pub const DOWNLOAD_BLOCKED: &str = "Installers, executables, and scripts are blocked.";

pub fn blocked_type(name: &str, mime: &str) -> bool {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let Some((_, extension)) = name.rsplit_once('.') else {
        return blocked_mime(mime);
    };
    matches!(
        extension.trim().to_ascii_lowercase().as_str(),
        "app"
            | "appimage"
            | "apk"
            | "bat"
            | "bin"
            | "cmd"
            | "com"
            | "command"
            | "cpl"
            | "deb"
            | "desktop"
            | "dmg"
            | "dll"
            | "exe"
            | "hta"
            | "jar"
            | "js"
            | "jse"
            | "ksh"
            | "lnk"
            | "msi"
            | "msp"
            | "pkg"
            | "pl"
            | "ps1"
            | "psm1"
            | "py"
            | "pyw"
            | "rb"
            | "rpm"
            | "scpt"
            | "scr"
            | "sh"
            | "so"
            | "vbe"
            | "vbs"
            | "wsf"
            | "wsh"
            | "xip"
            | "zsh"
            | "fish"
            | "bash"
            | "pif"
            | "reg"
            | "workflow"
            | "php"
            | "mjs"
            | "cjs"
            | "lua"
    ) || blocked_mime(mime)
}

fn blocked_mime(mime: &str) -> bool {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "application/vnd.microsoft.portable-executable"
            | "application/x-msdownload"
            | "application/x-ms-installer"
            | "application/x-apple-diskimage"
            | "application/vnd.apple.installer+xml"
            | "application/x-executable"
            | "application/x-mach-binary"
            | "application/x-dosexec"
            | "application/java-archive"
            | "application/javascript"
            | "text/javascript"
            | "application/x-sh"
            | "application/x-shellscript"
            | "text/x-shellscript"
            | "text/x-python"
            | "application/x-deb"
            | "application/x-rpm"
    )
}

pub fn save_received(
    path: &Path,
    encoded: &str,
    expected_size: Option<u64>,
    keep_existing: bool,
) -> Result<(), String> {
    if blocked_type(&path.to_string_lossy(), "") {
        return Err(DOWNLOAD_BLOCKED.into());
    }
    let engine = if encoded.ends_with('=') {
        &URL_SAFE
    } else {
        &URL_SAFE_NO_PAD
    };
    let mut decoded = DecoderReader::new(encoded.as_bytes(), engine);
    let mut prefix = Vec::new();
    decoded
        .by_ref()
        .take(4096)
        .read_to_end(&mut prefix)
        .map_err(|_| "Gmail returned invalid attachment data.")?;
    let trimmed = prefix
        .strip_prefix(&[0xef, 0xbb, 0xbf])
        .unwrap_or(&prefix)
        .trim_ascii_start();
    if trimmed.starts_with(b"#!")
        || matches!(
            prefix.as_slice(),
            [b'M', b'Z', ..]
                | [0x7f, b'E', b'L', b'F', ..]
                | [0xca, 0xfe, 0xba, 0xbe, ..]
                | [0xbe, 0xba, 0xfe, 0xca, ..]
                | [0xfe, 0xed, 0xfa, 0xce | 0xcf, ..]
                | [0xce | 0xcf, 0xfa, 0xed, 0xfe, ..]
                | [b'x', b'a', b'r', b'!', ..]
        )
    {
        return Err(DOWNLOAD_BLOCKED.into());
    }
    let save_error = |_| "Could not save the attachment.";
    let parent = path.parent().ok_or("Choose a valid destination.")?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(save_error)?;
    file.write_all(&prefix).map_err(save_error)?;
    let copied = io::copy(&mut decoded, &mut file)
        .map_err(|_| "Could not finish writing the attachment.")?;
    if expected_size.is_some_and(|size| size != copied + prefix.len() as u64) {
        return Err("Gmail returned an incomplete attachment.".into());
    }
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let quarantine = format!("0081;{:x};GrapeMail;", time.as_secs());
    xattr::set(file.path(), "com.apple.quarantine", quarantine.as_bytes()).map_err(save_error)?;
    file.as_file().sync_all().map_err(save_error)?;
    if keep_existing {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let extension = path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let mut candidate = path.to_path_buf();
        for number in 2..=10_000 {
            match file.persist_noclobber(&candidate) {
                Ok(_) => return Ok(()),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    file = error.file;
                    candidate = path.with_file_name(format!("{stem} ({number}){extension}"));
                }
                Err(_) => return Err("Could not save the attachment.".into()),
            }
        }
        return Err("Could not find an available attachment filename.".into());
    }
    file.persist(path)
        .map_err(|_| "Could not save the attachment.")?;
    Ok(())
}

pub fn load(paths: &[PathBuf], mut remaining: u64) -> Result<Vec<FileAttachment>, String> {
    paths
        .iter()
        .map(|path| {
            let file = read_file(path, remaining)?;
            remaining -= file.bytes.len() as u64;
            Ok(file)
        })
        .collect()
}

fn read_file(path: &Path, remaining: u64) -> Result<FileAttachment, String> {
    let name = path
        .file_name()
        .ok_or("Select a file with a valid name.")?
        .to_string_lossy()
        .into_owned();
    let unreadable = || format!("Could not read “{name}”.");
    let metadata = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !metadata.is_file() {
        return Err(format!("“{name}” is not a regular file."));
    }
    if metadata.len() > remaining {
        return Err(SIZE_ERROR.into());
    }
    let file = File::open(path).map_err(|_| unreadable())?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(remaining + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.len() as u64 > remaining {
        return Err(SIZE_ERROR.into());
    }
    Ok(FileAttachment {
        name,
        mime: mime_guess::from_path(path)
            .first_or_octet_stream()
            .to_string(),
        bytes: bytes.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_publish_only_complete_unblocked_files() {
        use base64::Engine;

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("report.txt");
        let encoded = URL_SAFE_NO_PAD.encode(b"report");
        save_received(&path, &encoded, Some(6), false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"report");
        assert!(xattr::get(&path, "com.apple.quarantine").unwrap().is_some());

        save_received(&path, &URL_SAFE_NO_PAD.encode("new"), Some(3), true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"report");
        let copy = path.with_file_name("report (2).txt");
        assert_eq!(std::fs::read(&copy).unwrap(), b"new");
        assert!(save_received(&path, &encoded, Some(7), false).is_err());
        let script = URL_SAFE_NO_PAD.encode(b"#!/bin/sh");
        assert_eq!(
            save_received(&path, &script, None, false).unwrap_err(),
            DOWNLOAD_BLOCKED
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"report");
        assert!(blocked_type("readme.pdf.ExE", "application/octet-stream"));
        assert!(blocked_type("update.bin", "application/x-executable"));
        assert!(!blocked_type("photos.zip", "application/zip"));
    }

    #[test]
    fn selected_files_are_snapshotted_and_checked_against_the_combined_limit() {
        let path =
            std::env::temp_dir().join(format!("grapemail-attachment-{}.txt", std::process::id()));
        std::fs::write(&path, b"initial file").unwrap();
        let snap = load(std::slice::from_ref(&path), 12).unwrap();
        assert!(load(&[path.clone(), path.clone()], 12).is_err());
        std::fs::write(&path, b"replacement").unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(&*snap[0].bytes, b"initial file");
        assert_eq!(snap[0].mime, "text/plain");
    }
}

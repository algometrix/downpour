//! Recognizes a text reply saved in place of the file.
//!
//! Some servers answer an expired link with a success status and a short body
//! such as `Expired`, or with an error page. Status, size, and ranges all look
//! right then; only the content shows that it is not the file.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use crate::category::{split_archive_extension, VIDEO_EXTENSIONS};

/// Replies are short; a longer file is never read.
const MAX_MESSAGE_BYTES: u64 = 64 * 1024;
/// Longer replies are pages, not something to show in the list.
const MAX_QUOTED_CHARS: usize = 80;

/// Formats whose files are never plain text, besides [`VIDEO_EXTENSIONS`] and
/// `.tar.gz`. Formats that can be all text, such as PDF, are left out.
const BINARY_EXTENSIONS: &[&str] = &[
    "zip", "rar", "7z", "tar", "tgz", "bz2", "xz", "zst", "iso", "cab", // archives
    "mp3", "flac", "wav", "aac", "ogg", "m4a", "opus", "wma", // music
    "exe", "msi", "msix", "dmg", "pkg", "deb", "rpm", "appimage", "apk", // programs
];

/// What the server said instead of sending the file.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "the server sent {} instead of the file; the link has probably expired, so get a new one from the website",
    describe_quote(.quote.as_deref())
)]
pub struct ServerMessage {
    /// The text itself, when it is one short line.
    quote: Option<String>,
}

fn describe_quote(quote: Option<&str>) -> String {
    match quote {
        Some(quote) => format!("the message \"{quote}\""),
        None => "a text page".to_owned(),
    }
}

/// Reads the finished `content` when it is short enough to be a message, and
/// returns that message if a file named `file_name` cannot be text.
pub(crate) fn sent_instead_of_file(
    file_name: &str,
    content: &Path,
) -> io::Result<Option<ServerMessage>> {
    if !is_binary_format(file_name) {
        return Ok(None);
    }
    let file = File::open(content)?;
    if file.metadata()?.len() > MAX_MESSAGE_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(MAX_MESSAGE_BYTES).read_to_end(&mut bytes)?;
    Ok(message_in(&bytes))
}

fn is_binary_format(file_name: &str) -> bool {
    let Some((_, extension)) = file_name.rsplit_once('.') else {
        return false;
    };
    let extension =
        split_archive_extension(file_name).unwrap_or_else(|| extension.to_ascii_lowercase());
    // Servers may unpack a lone .gz on the way, so `data.csv.gz` can rightly
    // arrive as text. An unpacked tar is still binary.
    if extension == "gz" {
        return file_name.to_ascii_lowercase().ends_with(".tar.gz");
    }
    [BINARY_EXTENSIONS, VIDEO_EXTENSIONS]
        .iter()
        .any(|formats| formats.contains(&extension.as_str()))
}

fn message_in(bytes: &[u8]) -> Option<ServerMessage> {
    if is_html(bytes) {
        return Some(ServerMessage { quote: None });
    }
    let text = std::str::from_utf8(bytes).ok()?.trim();
    let is_text = !text.is_empty()
        && text
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\t' | '\r' | '\n'));
    if !is_text {
        return None;
    }
    let is_short_line =
        !text.contains(['\r', '\n', '<']) && text.chars().count() <= MAX_QUOTED_CHARS;
    Some(ServerMessage {
        quote: is_short_line.then(|| text.to_owned()),
    })
}

/// Pages in older encodings are not valid UTF-8, but their markup is ASCII.
fn is_html(bytes: &[u8]) -> bool {
    let start = bytes.trim_ascii_start();
    ["<!doctype html", "<html"].iter().any(|opening| {
        start
            .get(..opening.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(opening.as_bytes()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_line_is_quoted() {
        let message = message_in(b"Expired\r\n").unwrap();
        assert!(message.to_string().contains("\"Expired\""), "{message}");
    }

    #[test]
    fn pages_and_long_lines_are_messages_but_not_quoted() {
        let long_line = "x".repeat(MAX_QUOTED_CHARS + 1);
        for content in [
            &b"<html><body>Link expired</body></html>"[..],
            b"\n<!DOCTYPE HTML><p>Lien expir\xe9</p>",
            b"<p>Link expired</p>",
            long_line.as_bytes(),
        ] {
            assert_eq!(message_in(content), Some(ServerMessage { quote: None }));
        }
    }

    #[test]
    fn binary_or_empty_content_is_no_message() {
        for content in [
            &b"Rar!\x1a\x07\x00"[..],
            b"PK\x05\x06\0\0\0\0",
            b"\xff\xfb\x90",
            b"",
        ] {
            assert_eq!(message_in(content), None, "{content:?}");
        }
    }

    #[test]
    fn only_formats_that_are_never_text_are_checked() {
        for name in [
            "a.RAR",
            "a.part2.rar",
            "a.z02",
            "a.7z.001",
            "a.tar.gz",
            "a.tgz",
            "clip.mp4",
            "setup.exe",
        ] {
            assert!(is_binary_format(name), "{name}");
        }
        for name in [
            "notes.txt",
            "data.csv",
            "data.csv.gz",
            "paper.pdf",
            "main.ts",
            "notes.txt.001",
            "README",
        ] {
            assert!(!is_binary_format(name), "{name}");
        }
    }

    #[test]
    fn only_short_files_of_binary_formats_are_read_as_messages() {
        let path = std::env::temp_dir().join(format!("server-message-test-{}", std::process::id()));
        let longest = vec![b'x'; MAX_MESSAGE_BYTES as usize];
        std::fs::write(&path, &longest).unwrap();
        let longest_as_rar = sent_instead_of_file("a.rar", &path).unwrap();
        let longest_as_text = sent_instead_of_file("notes.txt", &path).unwrap();
        std::fs::write(&path, [&longest[..], b"x"].concat()).unwrap();
        let too_long = sent_instead_of_file("a.rar", &path).unwrap();
        std::fs::remove_file(&path).unwrap();

        assert!(longest_as_rar.is_some());
        assert_eq!(longest_as_text, None);
        assert_eq!(too_long, None);
    }
}

//! Something the person handed over: a pasted image, a dropped PDF, a text file.
//!
//! Classification and limits are decided here, before anything is read into
//! memory or sent anywhere, so an unsupported or oversized file is refused with
//! a sentence rather than a stack of bytes reaching a model. Images become the
//! same resized JPEG the screen path sends; PDFs go through the same
//! `pdf-extract` the document import uses; text is used as it is.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::vision::capture::{Screenshot, ScreenshotInfo};

/// Long edge an attached image is shrunk to. The document import uses the same
/// figure: enough for text in a photo or a screenshot to stay readable.
pub const IMAGE_MAX_EDGE: u32 = 1_600;

/// Largest image accepted, before it is shrunk.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Largest PDF accepted. Bigger is a book, not something to answer a question
/// about mid-interview.
pub const MAX_PDF_BYTES: usize = 20 * 1024 * 1024;
/// Largest text file accepted.
pub const MAX_TEXT_BYTES: usize = 512 * 1024;
/// Most characters of extracted text carried into an answer. The rest is cut
/// with a marker, so the model knows it is reading a part.
pub const MAX_CONTEXT_CHARS: usize = 12_000;
/// Longest typed question accepted.
pub const MAX_QUESTION_CHARS: usize = 2_000;

/// What sort of thing was attached, which decides how it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    Pdf,
    Text,
}

impl AttachmentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Text => "text",
        }
    }

    /// The size limit for this kind.
    pub const fn max_bytes(self) -> usize {
        match self {
            Self::Image => MAX_IMAGE_BYTES,
            Self::Pdf => MAX_PDF_BYTES,
            Self::Text => MAX_TEXT_BYTES,
        }
    }
}

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif"];
/// Plain text and source code. Code files are the common case in a technical
/// interview — the task's starter file, a stack trace saved as a log.
const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "text", "md", "markdown", "log", "csv", "tsv", "json", "yaml", "yml", "toml", "xml",
    "html", "htm", "css", "scss", "sql", "sh", "ps1", "bat", "rs", "py", "js", "jsx", "ts", "tsx",
    "java", "kt", "kts", "go", "c", "h", "cpp", "hpp", "cc", "cs", "rb", "php", "swift", "scala",
    "dart", "lua", "r", "ini", "cfg", "conf", "env", "graphql", "proto", "vue", "svelte",
];

/// Decide what a file is from its name, falling back to the MIME type the
/// clipboard or the browser reported.
pub fn classify(name: &str, mime: Option<&str>) -> Result<AttachmentKind> {
    let extension = Path::new(name)
        .extension()
        .map(|value| value.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        return Ok(AttachmentKind::Image);
    }
    if extension == "pdf" {
        return Ok(AttachmentKind::Pdf);
    }
    if TEXT_EXTENSIONS.contains(&extension.as_str()) {
        return Ok(AttachmentKind::Text);
    }

    let mime = mime.unwrap_or_default().to_ascii_lowercase();
    if mime.starts_with("image/") && !mime.contains("svg") {
        return Ok(AttachmentKind::Image);
    }
    if mime == "application/pdf" {
        return Ok(AttachmentKind::Pdf);
    }
    if mime.starts_with("text/") || mime == "application/json" {
        return Ok(AttachmentKind::Text);
    }

    Err(AppError::validation(if extension.is_empty() {
        format!(
            "`{name}` has no file type this can read. Images, PDFs and text files are supported."
        )
    } else {
        format!(
            "`.{extension}` files are not supported here. Images (PNG, JPG, WebP, GIF, BMP), \
             PDFs and text or code files are."
        )
    }))
}

/// Refuse a file over its kind's limit, saying both sizes.
pub fn check_size(kind: AttachmentKind, bytes: usize) -> Result<()> {
    if bytes == 0 {
        return Err(AppError::validation("that file is empty"));
    }
    let limit = kind.max_bytes();
    if bytes > limit {
        return Err(AppError::validation(format!(
            "that {} is {}; the limit for {}s is {}",
            kind.as_str(),
            human_size(bytes),
            kind.as_str(),
            human_size(limit)
        )));
    }
    Ok(())
}

fn human_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// How an attachment arrived from the overlay.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "source", rename_all = "camelCase")]
pub enum AttachmentInput {
    /// A file the person dropped on the overlay or chose in the picker.
    #[serde(rename_all = "camelCase")]
    Path { path: String },
    /// Clipboard or picker bytes, base64 encoded.
    #[serde(rename_all = "camelCase")]
    Bytes {
        name: String,
        #[serde(default)]
        mime: Option<String>,
        base64: String,
    },
    /// A long pasted text, carried as an attachment rather than as the question.
    #[serde(rename_all = "camelCase")]
    Text { name: String, text: String },
}

/// An attachment, read and ready to use.
#[derive(Debug, Clone)]
pub enum LoadedAttachment {
    /// Pixels for the vision model, already shrunk and encoded.
    Image { name: String, image: Screenshot },
    /// Text to carry as it is (after the length cap).
    Text {
        name: String,
        kind: AttachmentKind,
        text: String,
        truncated: bool,
    },
}

impl LoadedAttachment {
    pub fn name(&self) -> &str {
        match self {
            Self::Image { name, .. } | Self::Text { name, .. } => name,
        }
    }

    pub const fn kind(&self) -> AttachmentKind {
        match self {
            Self::Image { .. } => AttachmentKind::Image,
            Self::Text { kind, .. } => *kind,
        }
    }
}

/// Read an attachment. Blocking (file IO, PDF parsing, image decoding): call
/// it off the async runtime.
pub fn load(input: AttachmentInput) -> Result<LoadedAttachment> {
    match input {
        AttachmentInput::Path { path } => {
            let path = PathBuf::from(path);
            let name = path
                .file_name()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".to_owned());
            let kind = classify(&name, None)?;
            let size = std::fs::metadata(&path)
                .map_err(|error| AppError::io(&path, error))?
                .len();
            check_size(kind, usize::try_from(size).unwrap_or(usize::MAX))?;
            let bytes = std::fs::read(&path).map_err(|error| AppError::io(&path, error))?;
            from_bytes(name, kind, &bytes)
        }
        AttachmentInput::Bytes { name, mime, base64 } => {
            use base64::Engine as _;
            let kind = classify(&name, mime.as_deref())?;
            // The encoded length bounds the decoded one, so an oversized paste
            // is refused before it is decoded into memory a second time.
            check_size(kind, base64.len() / 4 * 3)?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(base64.trim())
                .map_err(|_| AppError::validation("the attachment was not valid base64"))?;
            check_size(kind, bytes.len())?;
            from_bytes(name, kind, &bytes)
        }
        AttachmentInput::Text { name, text } => {
            check_size(AttachmentKind::Text, text.len())?;
            text_attachment(name, AttachmentKind::Text, text)
        }
    }
}

/// Read bytes already known to be of `kind` and within its limit.
pub fn from_bytes(name: String, kind: AttachmentKind, bytes: &[u8]) -> Result<LoadedAttachment> {
    match kind {
        AttachmentKind::Image => Ok(LoadedAttachment::Image {
            image: image_from_bytes(&name, bytes)?,
            name,
        }),
        AttachmentKind::Pdf => {
            let text = pdf_text(bytes)?;
            text_attachment(name, kind, text)
        }
        AttachmentKind::Text => {
            // A NUL is the cheapest reliable sign of a binary file wearing a
            // text extension. Reading one as text sends the model gibberish.
            if bytes.contains(&0) {
                return Err(AppError::validation(format!(
                    "`{name}` looks like a binary file, not text"
                )));
            }
            text_attachment(name, kind, String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

fn text_attachment(name: String, kind: AttachmentKind, text: String) -> Result<LoadedAttachment> {
    if text.trim().is_empty() {
        return Err(AppError::validation(match kind {
            AttachmentKind::Pdf => format!(
                "no text could be read from `{name}`. If it is a scan it has no text layer — \
                 attach a screenshot of the page instead."
            ),
            _ => format!("`{name}` has no text in it"),
        }));
    }
    let (text, truncated) = cap_chars(text.trim(), MAX_CONTEXT_CHARS);
    Ok(LoadedAttachment::Text {
        name,
        kind,
        text,
        truncated,
    })
}

/// The text layer of a PDF, through the same extractor the document import uses.
pub fn pdf_text(bytes: &[u8]) -> Result<String> {
    if !bytes.starts_with(b"%PDF") {
        return Err(AppError::validation("that file does not look like a PDF"));
    }
    // The extractor can panic on malformed input; a broken file must cost an
    // error message, not the process.
    let extracted = std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem(bytes))
        .map_err(|_| AppError::validation("that PDF could not be read; it may be damaged"))?;
    extracted.map_err(|error| AppError::validation(format!("could not read that PDF: {error}")))
}

/// Decode, shrink and encode an image exactly as a screenshot would be.
pub fn image_from_bytes(name: &str, bytes: &[u8]) -> Result<Screenshot> {
    let began = std::time::Instant::now();
    let decoded = image::load_from_memory(bytes).map_err(|error| {
        AppError::validation(format!("could not read `{name}` as an image: {error}"))
    })?;
    let (source_width, source_height) = (decoded.width(), decoded.height());
    let resized = crate::vision::capture::resize_to_fit(decoded, IMAGE_MAX_EDGE);
    let (width, height) = (resized.width(), resized.height());
    let jpeg = crate::vision::capture::encode_jpeg(&resized)?;
    Ok(Screenshot {
        info: ScreenshotInfo {
            display: format!("attachment: {name}"),
            source_width,
            source_height,
            width,
            height,
            bytes: jpeg.len(),
            capture_ms: 0,
            encode_ms: began.elapsed().as_millis() as u64,
        },
        jpeg,
    })
}

/// Keep at most `limit` characters, marking the cut.
pub fn cap_chars(text: &str, limit: usize) -> (String, bool) {
    if text.chars().count() <= limit {
        return (text.to_owned(), false);
    }
    let kept: String = text.chars().take(limit).collect();
    (
        format!("{kept}\n[… the rest was cut to keep the request small]"),
        true,
    )
}

/// A one-line summary of a text attachment, for the question when none was
/// typed: its first meaningful line, shortened. No model call.
pub fn first_line(text: &str, limit: usize) -> Option<String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| line.chars().any(char::is_alphanumeric))?;
    let (short, cut) = cap_plain(line, limit);
    Some(if cut { format!("{short}…") } else { short })
}

fn cap_plain(text: &str, limit: usize) -> (String, bool) {
    if text.chars().count() <= limit {
        (text.to_owned(), false)
    } else {
        (
            text.chars()
                .take(limit)
                .collect::<String>()
                .trim_end()
                .to_owned(),
            true,
        )
    }
}

/// Validate the typed part of a question.
pub fn clean_question(question: Option<&str>) -> Result<Option<String>> {
    let Some(question) = question.map(str::trim).filter(|q| !q.is_empty()) else {
        return Ok(None);
    };
    if question.chars().count() > MAX_QUESTION_CHARS {
        return Err(AppError::validation(format!(
            "the question is longer than {MAX_QUESTION_CHARS} characters; paste long text as an attachment"
        )));
    }
    Ok(Some(question.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    #[test]
    fn files_are_classified_by_extension_first() {
        assert_eq!(classify("shot.PNG", None).unwrap(), AttachmentKind::Image);
        assert_eq!(
            classify("photo.jpeg", Some("text/plain")).unwrap(),
            AttachmentKind::Image
        );
        assert_eq!(classify("task.pdf", None).unwrap(), AttachmentKind::Pdf);
        assert_eq!(classify("notes.md", None).unwrap(), AttachmentKind::Text);
        assert_eq!(classify("solution.rs", None).unwrap(), AttachmentKind::Text);
        assert_eq!(classify("trace.log", None).unwrap(), AttachmentKind::Text);
    }

    #[test]
    fn a_clipboard_image_without_a_name_is_classified_by_mime() {
        assert_eq!(
            classify("image", Some("image/png")).unwrap(),
            AttachmentKind::Image
        );
        assert_eq!(
            classify("blob", Some("application/pdf")).unwrap(),
            AttachmentKind::Pdf
        );
        assert_eq!(
            classify("clip", Some("text/plain")).unwrap(),
            AttachmentKind::Text
        );
    }

    #[test]
    fn unsupported_files_are_refused_with_what_is_supported() {
        let error = classify("cv.docx", None).expect_err("refused");
        assert!(error.to_string().contains(".docx"));
        assert!(error.to_string().contains("PDFs"));

        // An SVG is an image type but a script-capable XML document; the
        // vision path takes raster images only.
        assert!(classify("logo", Some("image/svg+xml")).is_err());
        assert!(classify("archive.zip", Some("application/zip")).is_err());
        assert!(classify("noextension", None).is_err());
    }

    #[test]
    fn each_kind_has_its_own_size_limit() {
        assert!(check_size(AttachmentKind::Image, MAX_IMAGE_BYTES).is_ok());
        let error = check_size(AttachmentKind::Image, MAX_IMAGE_BYTES + 1).expect_err("too big");
        assert!(error.to_string().contains("limit for images is 10.0 MB"));

        assert!(check_size(AttachmentKind::Pdf, MAX_PDF_BYTES).is_ok());
        assert!(check_size(AttachmentKind::Pdf, MAX_PDF_BYTES + 1).is_err());
        assert!(check_size(AttachmentKind::Text, MAX_TEXT_BYTES + 1).is_err());
        assert!(
            check_size(AttachmentKind::Text, 0).is_err(),
            "an empty file is refused"
        );
    }

    #[test]
    fn an_oversized_paste_is_refused_before_it_is_decoded() {
        let huge = "A".repeat(MAX_TEXT_BYTES * 2);
        let error = load(AttachmentInput::Bytes {
            name: "big.txt".into(),
            mime: None,
            base64: huge,
        })
        .expect_err("too big");
        assert!(error.to_string().contains("limit"));
    }

    #[test]
    fn a_text_file_is_used_as_it_is() {
        let encoded = base64::engine::general_purpose::STANDARD.encode("fn main() {}\n");
        let loaded = load(AttachmentInput::Bytes {
            name: "main.rs".into(),
            mime: None,
            base64: encoded,
        })
        .expect("loaded");
        match loaded {
            LoadedAttachment::Text {
                text,
                kind,
                truncated,
                ..
            } => {
                assert_eq!(text, "fn main() {}");
                assert_eq!(kind, AttachmentKind::Text);
                assert!(!truncated);
            }
            LoadedAttachment::Image { .. } => panic!("text came back as an image"),
        }
    }

    #[test]
    fn a_binary_file_with_a_text_extension_is_refused() {
        let error =
            from_bytes("data.txt".into(), AttachmentKind::Text, b"ab\0cd").expect_err("binary");
        assert!(error.to_string().contains("binary"));
    }

    #[test]
    fn long_text_is_cut_with_a_marker() {
        let long = "x".repeat(MAX_CONTEXT_CHARS + 50);
        let loaded = load(AttachmentInput::Text {
            name: "pasted text".into(),
            text: long,
        })
        .expect("loaded");
        let LoadedAttachment::Text {
            text, truncated, ..
        } = loaded
        else {
            panic!("expected text");
        };
        assert!(truncated);
        assert!(text.contains("the rest was cut"));
        assert!(text.chars().count() < MAX_CONTEXT_CHARS + 100);
    }

    /// A one-page PDF with a real text layer, built in memory.
    fn tiny_pdf(line: &str) -> Vec<u8> {
        use lopdf::{
            content::{Content, Operation},
            dictionary, Object, Stream,
        };
        let mut doc = lopdf::Document::with_version("1.5");
        let pages = doc.new_object_id();
        let font =
            doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![50.into(), 700.into()]),
                Operation::new("Tj", vec![Object::string_literal(line)]),
                Operation::new("ET", vec![]),
            ],
        };
        let stream = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page = doc.add_object(dictionary! {
            "Type"=>"Page",
            "Parent"=>pages,
            "MediaBox"=>vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents"=>stream,
            "Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font}},
        });
        doc.objects.insert(
            pages,
            dictionary! {"Type"=>"Pages","Kids"=>vec![page.into()],"Count"=>1}.into(),
        );
        let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn pdf_text_is_extracted_from_a_tiny_fixture() {
        let bytes = tiny_pdf("Reverse a linked list in place");
        let loaded = from_bytes("task.pdf".into(), AttachmentKind::Pdf, &bytes).expect("read");
        let LoadedAttachment::Text { text, kind, .. } = loaded else {
            panic!("expected text");
        };
        assert_eq!(kind, AttachmentKind::Pdf);
        assert!(
            text.contains("Reverse a linked list in place"),
            "got {text:?}"
        );
    }

    #[test]
    fn something_that_is_not_a_pdf_is_refused_without_parsing() {
        let error = pdf_text(b"hello").expect_err("not a pdf");
        assert!(error.to_string().contains("does not look like a PDF"));
    }

    #[test]
    fn a_pasted_image_becomes_a_shrunk_jpeg() {
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(3_200, 1_800))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);

        let loaded = load(AttachmentInput::Bytes {
            name: "image.png".into(),
            mime: Some("image/png".into()),
            base64: encoded,
        })
        .expect("loaded");
        let LoadedAttachment::Image { image, .. } = loaded else {
            panic!("expected an image");
        };
        assert_eq!(image.info.width, IMAGE_MAX_EDGE);
        assert_eq!(image.info.height, 900);
        assert_eq!(&image.jpeg[..2], &[0xff, 0xd8]);
    }

    #[test]
    fn the_first_meaningful_line_summarises_a_text() {
        assert_eq!(
            first_line("\n\n  ---\nDesign a rate limiter for an API\nmore", 80).as_deref(),
            Some("Design a rate limiter for an API")
        );
        assert_eq!(first_line("abcdefghij", 4).as_deref(), Some("abcd…"));
        assert_eq!(first_line("   \n --- \n", 10), None);
    }

    #[test]
    fn a_question_is_trimmed_and_bounded() {
        assert_eq!(
            clean_question(Some("  why?  ")).unwrap().as_deref(),
            Some("why?")
        );
        assert_eq!(clean_question(Some("   ")).unwrap(), None);
        assert!(clean_question(Some(&"q".repeat(MAX_QUESTION_CHARS + 1))).is_err());
    }
}

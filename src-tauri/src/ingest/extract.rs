//! Getting text out of a file.
//!
//! Text only. Turning that text into a note somebody would want in their vault
//! is a model's job and lives in [`super::note`] — this module is deliberately
//! dumb, so a failure here is unambiguously "the file could not be read" rather
//! than "the model made a mess of it".
//!
//! An image has no text to extract, so it comes back as [`Extracted::Image`]
//! and the caller sends the pixels to a vision model instead. Keeping that
//! distinction in the type stops an image silently becoming an empty note.

use std::path::Path;

use crate::error::{AppError, Result};

/// Files larger than this are refused.
///
/// A 200 MB PDF is a scanned book, and turning one into vault notes is not what
/// this feature is for — it would spend a long time and produce something
/// nobody reads.
pub const MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Most decompressed `.docx` body XML that will be read into memory.
///
/// [`MAX_BYTES`] bounds the file on disk, and for a zip that is the compressed
/// size — which says nothing about what it expands to. This is the bound that
/// actually protects memory. Generous for a document: `word/document.xml` runs
/// to a few megabytes for a book, and this is sixty-four.
pub const MAX_DOCUMENT_XML_BYTES: u64 = 64 * 1024 * 1024;

/// What came out of a file.
#[derive(Debug, Clone)]
pub enum Extracted {
    /// Text, ready for a model to turn into a note.
    Text { text: String, kind: SourceKind },
    /// Pixels. There is nothing to read without a vision model.
    Image { jpeg: Vec<u8>, kind: SourceKind },
}

impl Extracted {
    pub const fn kind(&self) -> SourceKind {
        match self {
            Self::Text { kind, .. } | Self::Image { kind, .. } => *kind,
        }
    }
}

/// What sort of file this came from, for the note's provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Markdown,
    PlainText,
    Pdf,
    Word,
    Image,
}

impl SourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::PlainText => "text",
            Self::Pdf => "pdf",
            Self::Word => "word",
            Self::Image => "image",
        }
    }

    /// Work out the kind from a file extension.
    pub fn of(path: &Path) -> Result<Self> {
        let extension = path
            .extension()
            .map(|value| value.to_string_lossy().to_lowercase())
            .unwrap_or_default();

        match extension.as_str() {
            "md" | "markdown" => Ok(Self::Markdown),
            "txt" | "text" | "log" | "csv" => Ok(Self::PlainText),
            "pdf" => Ok(Self::Pdf),
            "docx" => Ok(Self::Word),
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" => Ok(Self::Image),

            // Said plainly rather than attempted. The legacy binary format is a
            // different thing entirely from .docx, and a best-effort read of it
            // produces convincing gibberish — which is worse than a refusal,
            // because it ends up in the vault looking like a real note.
            "doc" => Err(AppError::validation(
                "`.doc` is the legacy Word format and cannot be read reliably. \
                 Open it in Word and save as `.docx`, or export to PDF.",
            )),
            "" => Err(AppError::validation(
                "that file has no extension, so there is no way to tell what it is",
            )),
            other => Err(AppError::validation(format!(
                "`.{other}` files are not supported. Text, Markdown, PDF, \
                 .docx and images are."
            ))),
        }
    }
}

/// Read a file and get whatever content it holds.
pub fn extract(path: &Path) -> Result<Extracted> {
    let kind = SourceKind::of(path)?;

    let bytes = std::fs::metadata(path)
        .map_err(|error| AppError::io(path, error))?
        .len();
    if bytes > MAX_BYTES {
        return Err(AppError::validation(format!(
            "that file is {} MB; the limit is {} MB",
            bytes / 1024 / 1024,
            MAX_BYTES / 1024 / 1024
        )));
    }

    match kind {
        SourceKind::Markdown | SourceKind::PlainText => {
            let text = std::fs::read_to_string(path).map_err(|error| AppError::io(path, error))?;
            non_empty(text, kind, path)
        }
        SourceKind::Pdf => non_empty(read_pdf(path)?, kind, path),
        SourceKind::Word => non_empty(read_docx(path)?, kind, path),
        SourceKind::Image => Ok(Extracted::Image {
            jpeg: read_image_as_jpeg(path)?,
            kind,
        }),
    }
}

/// Refuse a file that yielded nothing.
///
/// A scanned PDF is the common case: it is pages of pictures with no text
/// layer, and extracting produces an empty string. Writing an empty note would
/// look like success.
fn non_empty(text: String, kind: SourceKind, path: &Path) -> Result<Extracted> {
    if text.trim().is_empty() {
        return Err(AppError::validation(format!(
            "no text could be read from `{}`. If it is a scan, it has no text \
             layer — run OCR over it first, or add it as an image instead.",
            path.display()
        )));
    }

    Ok(Extracted::Text { text, kind })
}

fn read_pdf(path: &Path) -> Result<String> {
    pdf_extract::extract_text(path)
        .map_err(|error| AppError::validation(format!("could not read that PDF: {error}")))
}

/// Pull the text out of a `.docx`.
///
/// The format is a zip; `word/document.xml` holds the body. Paragraph ends
/// become newlines, because without them the whole document arrives as one
/// line and chunks terribly.
fn read_docx(path: &Path) -> Result<String> {
    use quick_xml::events::Event;

    let file = std::fs::File::open(path).map_err(|error| AppError::io(path, error))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| AppError::validation(format!("that .docx is not readable: {error}")))?;

    let document = archive
        .by_name("word/document.xml")
        .map_err(|_| AppError::validation("that .docx has no document body; it may be corrupt"))?;

    // Read through a ceiling. `MAX_BYTES` bounds the file on disk, which is the
    // *compressed* size, and DEFLATE reaches ratios in the thousands on the
    // repetitive XML a .docx is made of — so a zip that passes that check can
    // still expand to more memory than the machine has. Taking a bounded read
    // and noticing the boundary was hit turns that into a sentence.
    let mut xml = String::new();
    let mut bounded = std::io::Read::take(document, MAX_DOCUMENT_XML_BYTES + 1);
    std::io::Read::read_to_string(&mut bounded, &mut xml)
        .map_err(|error| AppError::io(path, error))?;
    if xml.len() as u64 > MAX_DOCUMENT_XML_BYTES {
        return Err(AppError::validation(format!(
            "that .docx expands to more than {} MB of document body, which is more \
             than this can turn into a note. Split it, or export the part you want.",
            MAX_DOCUMENT_XML_BYTES / 1024 / 1024
        )));
    }

    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut text = String::new();
    let mut buffer = Vec::new();

    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Text(chunk)) => {
                text.push_str(&chunk.unescape().unwrap_or_default());
            }
            // A paragraph or an explicit break is a line ending.
            Ok(Event::End(tag)) if tag.name().as_ref() == b"w:p" => text.push('\n'),
            Ok(Event::Empty(tag)) if tag.name().as_ref() == b"w:br" => text.push('\n'),
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => {
                return Err(AppError::validation(format!(
                    "that .docx could not be parsed: {error}"
                )))
            }
        }
        buffer.clear();
    }

    Ok(text)
}

/// Load an image and re-encode it as JPEG at a size a vision model will take.
fn read_image_as_jpeg(path: &Path) -> Result<Vec<u8>> {
    let image = image::open(path)
        .map_err(|error| AppError::validation(format!("could not read that image: {error}")))?;

    // The same resize the screen-capture path uses, for the same reason: a
    // full-resolution photograph is megabytes of upload for detail the model
    // does not need to read the text in it.
    let resized = crate::vision::capture::resize_to_fit(image, 1_600);
    crate::vision::capture::encode_jpeg(&resized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(directory: &Path, name: &str, contents: &str) -> std::path::PathBuf {
        let path = directory.join(name);
        std::fs::write(&path, contents).expect("written");
        path
    }

    #[test]
    fn the_kind_comes_from_the_extension() {
        assert_eq!(
            SourceKind::of(Path::new("a.md")).unwrap(),
            SourceKind::Markdown
        );
        assert_eq!(
            SourceKind::of(Path::new("a.TXT")).unwrap(),
            SourceKind::PlainText
        );
        assert_eq!(SourceKind::of(Path::new("a.pdf")).unwrap(), SourceKind::Pdf);
        assert_eq!(
            SourceKind::of(Path::new("a.docx")).unwrap(),
            SourceKind::Word
        );
        assert_eq!(
            SourceKind::of(Path::new("a.PNG")).unwrap(),
            SourceKind::Image
        );
    }

    #[test]
    fn the_legacy_word_format_is_refused_with_a_way_out() {
        // A best-effort read of a binary .doc produces convincing gibberish,
        // which is worse than a refusal because it lands in the vault looking
        // like a real note.
        let error = SourceKind::of(Path::new("cv.doc")).expect_err("refused");
        let message = error.to_string();

        assert!(message.contains("legacy"));
        assert!(message.contains(".docx"), "and says what to do: {message}");
    }

    #[test]
    fn an_unsupported_type_names_what_is_supported() {
        let error = SourceKind::of(Path::new("notes.xlsx")).expect_err("refused");
        assert!(error.to_string().contains("not supported"));
        assert!(error.to_string().contains("PDF"));
    }

    #[test]
    fn a_file_with_no_extension_is_refused() {
        assert!(SourceKind::of(Path::new("README")).is_err());
    }

    #[test]
    fn plain_text_comes_back_as_written() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = write(directory.path(), "notes.txt", "Ran the migration in March.");

        match extract(&path).expect("extracted") {
            Extracted::Text { text, kind } => {
                assert_eq!(text.trim(), "Ran the migration in March.");
                assert_eq!(kind, SourceKind::PlainText);
            }
            other @ Extracted::Image { .. } => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_file_is_refused_rather_than_becoming_an_empty_note() {
        // The scanned-PDF case in miniature: extraction "succeeds" and yields
        // nothing, and writing that would look like success.
        let directory = tempfile::tempdir().expect("temp dir");
        let path = write(directory.path(), "blank.txt", "   \n\n  ");

        let error = extract(&path).expect_err("refused");
        assert!(error.to_string().contains("no text could be read"));
        assert!(error.to_string().contains("OCR"), "and suggests a way out");
    }

    #[test]
    fn a_file_that_is_not_there_says_so() {
        assert!(extract(Path::new("Z:/no/such/file.txt")).is_err());
    }

    #[test]
    fn a_docx_body_is_read_with_its_paragraph_breaks() {
        // Built here rather than committed as a binary fixture, so what the
        // test claims about the format is visible in the test.
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("cv.docx");

        let file = std::fs::File::create(&path).expect("created");
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file::<_, ()>(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .expect("entry");
        std::io::Write::write_all(
            &mut zip,
            br#"<?xml version="1.0"?><w:document xmlns:w="x"><w:body>
               <w:p><w:r><w:t>Senior engineer</w:t></w:r></w:p>
               <w:p><w:r><w:t>Cut p99 from 410ms to 74ms</w:t></w:r></w:p>
               </w:body></w:document>"#,
        )
        .expect("written");
        zip.finish().expect("finished");

        match extract(&path).expect("extracted") {
            Extracted::Text { text, kind } => {
                assert_eq!(kind, SourceKind::Word);
                assert!(text.contains("Senior engineer"));
                assert!(text.contains("74ms"));
                assert!(
                    text.contains("engineer\n") || text.contains("engineer \n"),
                    "paragraphs must end in a newline or the whole document is \
                     one line and chunks terribly: {text:?}"
                );
            }
            other @ Extracted::Image { .. } => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn a_docx_that_expands_past_the_ceiling_is_refused_rather_than_read() {
        // The zip bomb. `MAX_BYTES` measures the file on disk, which for a zip
        // is the compressed size — so a small, entirely valid `.docx` can hold a
        // body that expands to more memory than the machine has. Highly
        // compressible input on purpose, so the archive stays small.
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("bomb.docx");

        let file = std::fs::File::create(&path).expect("created");
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file::<_, ()>(
            "word/document.xml",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .expect("entry");
        let block = vec![b' '; 1024 * 1024];
        for _ in 0..(MAX_DOCUMENT_XML_BYTES / block.len() as u64 + 2) {
            std::io::Write::write_all(&mut zip, &block).expect("written");
        }
        zip.finish().expect("finished");

        let compressed = std::fs::metadata(&path).expect("metadata").len();
        assert!(
            compressed < MAX_BYTES,
            "the archive must pass the on-disk check, or it proves nothing: {compressed}"
        );

        let error = extract(&path).expect_err("refused");
        assert_eq!(error.kind(), "validation");
        assert!(
            error.to_string().contains("expands to more than"),
            "and says what happened: {error}"
        );
    }

    #[test]
    fn a_docx_missing_its_body_is_refused() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("broken.docx");

        let file = std::fs::File::create(&path).expect("created");
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file::<_, ()>("junk.txt", zip::write::SimpleFileOptions::default())
            .expect("entry");
        std::io::Write::write_all(&mut zip, b"nothing").expect("written");
        zip.finish().expect("finished");

        assert!(extract(&path).is_err());
    }

    #[test]
    fn an_image_comes_back_as_pixels_rather_than_empty_text() {
        // Keeping the distinction in the type is what stops an image silently
        // becoming a note with nothing in it.
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("screen.png");
        image::RgbImage::from_pixel(64, 48, image::Rgb([10, 20, 30]))
            .save(&path)
            .expect("saved");

        match extract(&path).expect("extracted") {
            Extracted::Image { jpeg, kind } => {
                assert_eq!(kind, SourceKind::Image);
                assert!(!jpeg.is_empty());
                assert_eq!(&jpeg[0..2], &[0xFF, 0xD8], "a JPEG starts with SOI");
            }
            other @ Extracted::Text { .. } => panic!("expected an image, got {other:?}"),
        }
    }

    #[test]
    fn a_file_over_the_size_limit_is_refused_before_it_is_read() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("huge.txt");
        std::fs::write(&path, vec![b'x'; (MAX_BYTES + 1) as usize]).expect("written");

        let error = extract(&path).expect_err("refused");
        assert!(error.to_string().contains("limit"));
    }
}

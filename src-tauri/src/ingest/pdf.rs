//! Page-aware PDF text and image extraction; unsupported encodings are retained and reported.
use super::document::{CompleteDocument, ImageMetadata};
use crate::error::{AppError, Result};
use lopdf::{Dictionary, Document, Object, Stream};
use std::{fmt::Write as _, path::Path};
fn pdf_error(error: impl std::fmt::Display) -> AppError {
    AppError::validation(format!("could not extract PDF: {error}"))
}
fn dictionary<'a>(doc: &'a Document, value: &'a Object) -> Result<&'a Dictionary> {
    match value {
        Object::Reference(id) => doc.get_dictionary(*id).map_err(pdf_error),
        _ => value.as_dict().map_err(pdf_error),
    }
}
pub(super) fn extract(path: &Path, folder: &str) -> Result<CompleteDocument> {
    let doc = Document::load(path).map_err(pdf_error)?;
    let pages = layout_pages(&doc)?;
    let mut out = CompleteDocument { text: String::new(), page_count: Some(pages.len()), images: vec![], warnings: vec!["PDF headings and table columns are inferred from font sizes and positions; page boundaries and wording are retained. Complex columns, vector graphics and untagged layouts may require consulting the original.".into()] };
    for ((number, id), text) in doc.get_pages().into_iter().zip(pages) {
        let _ = write!(out.text, "## Page {number}\n\n{text}\n\n");
        let (direct, inherited) = doc.get_page_resources(id).map_err(pdf_error)?;
        let resources = direct.or_else(|| {
            inherited
                .first()
                .and_then(|id| doc.get_dictionary(*id).ok())
        });
        if let Some(resources) = resources {
            let content = doc.get_page_content(id).map_err(pdf_error)?;
            extract_operations(&doc, &content, resources, number, folder, &mut out, 0)?;
        }
        if text.trim().is_empty() {
            out.warnings.push(format!("Page {number} has no extractable text; its original and extracted images are preserved. OCR is needed for text search."));
        }
    }
    Ok(out)
}
fn extract_operations(
    doc: &Document,
    bytes: &[u8],
    resources: &Dictionary,
    page: u32,
    folder: &str,
    out: &mut CompleteDocument,
    depth: usize,
) -> Result<()> {
    if depth > 32 {
        return Err(pdf_error("nested PDF forms exceed the extraction limit"));
    }
    let content = lopdf::content::Content::decode(bytes).map_err(pdf_error)?;
    for operation in content.operations {
        if operation.operator != "Do" {
            continue;
        }
        let name = operation
            .operands
            .first()
            .ok_or_else(|| pdf_error("image operation has no resource"))?
            .as_name()
            .map_err(pdf_error)?;
        let objects = dictionary(doc, resources.get(b"XObject").map_err(pdf_error)?)?;
        let object = objects.get(name).map_err(pdf_error)?;
        let object = match object {
            Object::Reference(id) => doc.get_object(*id).map_err(pdf_error)?,
            other => other,
        };
        let stream = object.as_stream().map_err(pdf_error)?;
        match stream
            .dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .map_err(pdf_error)?
        {
            b"Form" => {
                let form_resources = stream
                    .dict
                    .get(b"Resources")
                    .ok()
                    .map(|v| dictionary(doc, v))
                    .transpose()?
                    .unwrap_or(resources);
                let data = if stream.dict.get(b"Filter").is_err() {
                    stream.content.clone()
                } else {
                    stream.decompressed_content().map_err(pdf_error)?
                };
                extract_operations(doc, &data, form_resources, page, folder, out, depth + 1)?;
            }
            b"Image" => {
                let number = out
                    .images
                    .iter()
                    .filter(|(m, _)| m.page == Some(page))
                    .count()
                    + 1;
                let (extension, data, warning) = image_bytes(stream)?;
                if let Some(warning) = warning {
                    out.warnings
                        .push(format!("Page {page}, image {number}: {warning}"));
                }
                let path = format!("{folder}/images/page-{page:04}-image-{number:04}.{extension}");
                if extension == "bin" {
                    let _ = write!(
                        out.text,
                        "[Original encoded image {number}, page {page}](../{path})\n\n"
                    );
                } else {
                    let _ = write!(out.text, "![Image {number}, page {page}](../{path})\n\n");
                }
                if extension == "bin" {
                    let dict_path = format!("{path}.dictionary.txt");
                    out.images.push((
                        ImageMetadata {
                            path: dict_path,
                            page: Some(page),
                            image_number: number,
                        },
                        format!("{:?}", stream.dict).into_bytes(),
                    ));
                }
                out.images.push((
                    ImageMetadata {
                        path,
                        page: Some(page),
                        image_number: number,
                    },
                    data,
                ));
            }
            _ => {}
        }
    }
    Ok(())
}
fn image_bytes(stream: &Stream) -> Result<(&'static str, Vec<u8>, Option<String>)> {
    let filters = stream.filters().unwrap_or_default();
    if filters == vec![b"DCTDecode".as_slice()] {
        return Ok(("jpg", stream.content.clone(), None));
    }
    if filters == vec![b"JPXDecode".as_slice()] {
        return Ok((
            "jp2",
            stream.content.clone(),
            Some("JPEG 2000 image requires a compatible viewer.".into()),
        ));
    }
    let width = stream
        .dict
        .get(b"Width")
        .and_then(Object::as_i64)
        .map_err(pdf_error)?;
    let height = stream
        .dict
        .get(b"Height")
        .and_then(Object::as_i64)
        .map_err(pdf_error)?;
    let bits = stream
        .dict
        .get(b"BitsPerComponent")
        .and_then(Object::as_i64)
        .unwrap_or(1);
    let color = stream
        .dict
        .get(b"ColorSpace")
        .and_then(Object::as_name)
        .unwrap_or_default();
    if width <= 0 || height <= 0 || width.saturating_mul(height) > 64_000_000 {
        return Err(pdf_error("image dimensions exceed extraction limits"));
    }
    if bits == 8
        && (color == b"DeviceRGB" || color == b"DeviceGray")
        && stream.dict.get(b"Decode").is_err()
        && stream.dict.get(b"SMask").is_err()
    {
        let data = if filters.is_empty() {
            stream.content.clone()
        } else {
            stream.decompressed_content().map_err(pdf_error)?
        };
        let image = if color == b"DeviceRGB" {
            image::RgbImage::from_raw(width as u32, height as u32, data)
                .map(image::DynamicImage::ImageRgb8)
        } else {
            image::GrayImage::from_raw(width as u32, height as u32, data)
                .map(image::DynamicImage::ImageLuma8)
        };
        if let Some(image) = image {
            let mut cursor = std::io::Cursor::new(Vec::new());
            image
                .write_to(&mut cursor, image::ImageFormat::Png)
                .map_err(pdf_error)?;
            return Ok(("png", cursor.into_inner(), None));
        }
    }
    Ok((
        "bin",
        stream.content.clone(),
        Some("Unsupported image color space/filter/mask. Encoded image bytes and complete source PDF are preserved; see original for rendering.".into()),
    ))
}

#[derive(Default)]
struct Layout {
    pages: Vec<Vec<Line>>,
    current: Vec<Line>,
}
struct Line {
    y: f64,
    end: f64,
    size: f64,
    text: String,
}
impl pdf_extract::OutputDev for Layout {
    fn begin_page(
        &mut self,
        _: u32,
        _: &pdf_extract::MediaBox,
        _: Option<(f64, f64, f64, f64)>,
    ) -> std::result::Result<(), pdf_extract::OutputError> {
        self.current.clear();
        Ok(())
    }
    fn end_page(&mut self) -> std::result::Result<(), pdf_extract::OutputError> {
        self.pages.push(std::mem::take(&mut self.current));
        Ok(())
    }
    fn output_character(
        &mut self,
        trm: &pdf_extract::Transform,
        width: f64,
        _: f64,
        font_size: f64,
        ch: &str,
    ) -> std::result::Result<(), pdf_extract::OutputError> {
        let size = (trm.m11.abs().max(trm.m22.abs()) * font_size)
            .abs()
            .max(1.0);
        let (x, y) = (trm.m31, trm.m32);
        if self
            .current
            .last()
            .is_none_or(|l| (l.y - y).abs() > size * 0.5)
        {
            self.current.push(Line {
                y,
                end: x,
                size,
                text: String::new(),
            });
        }
        let line = self.current.last_mut().unwrap();
        if !line.text.is_empty() && x - line.end > size * 2.0 {
            line.text.push('\t');
        } else if !line.text.ends_with(char::is_whitespace) && x - line.end > size * 0.15 {
            line.text.push(' ');
        }
        line.text.push_str(ch);
        line.end = x + width * size;
        line.size = line.size.max(size);
        Ok(())
    }
    fn begin_word(&mut self) -> std::result::Result<(), pdf_extract::OutputError> {
        Ok(())
    }
    fn end_word(&mut self) -> std::result::Result<(), pdf_extract::OutputError> {
        Ok(())
    }
    fn end_line(&mut self) -> std::result::Result<(), pdf_extract::OutputError> {
        Ok(())
    }
}
fn layout_pages(doc: &Document) -> Result<Vec<String>> {
    let mut layout = Layout::default();
    pdf_extract::output_doc(doc, &mut layout).map_err(pdf_error)?;
    let mut sizes: Vec<f64> = layout
        .pages
        .iter()
        .flatten()
        .filter(|l| !l.text.trim().is_empty())
        .map(|l| l.size)
        .collect();
    sizes.sort_by(f64::total_cmp);
    let body = sizes.get(sizes.len() / 2).copied().unwrap_or(12.0);
    Ok(layout
        .pages
        .into_iter()
        .map(|lines| {
            let mut text = String::new();
            let mut table = false;
            for line in lines {
                let value = line.text.trim();
                if value.is_empty() {
                    continue;
                }
                if value.contains('\t') {
                    let cells: Vec<&str> = value.split('\t').collect();
                    let _ = writeln!(text, "| {} |", cells.join(" | "));
                    if !table {
                        let _ = writeln!(text, "|{}", " --- |".repeat(cells.len()));
                    }
                    table = true;
                } else {
                    table = false;
                    if line.size > body * 1.15 {
                        text.push_str("### ");
                    }
                    text.push_str(value);
                    text.push_str("\n\n");
                }
            }
            text
        })
        .collect())
}

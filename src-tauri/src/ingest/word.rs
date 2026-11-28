//! OOXML extraction without model rewriting. Relationships determine local image order.
use super::{
    document::{CompleteDocument, ImageMetadata},
    extract::MAX_DOCUMENT_XML_BYTES,
};
use crate::error::{AppError, Result};
use quick_xml::events::Event;
use std::{collections::HashMap, fmt::Write as _, io::Read, path::Path};
fn fail(error: impl std::fmt::Display) -> AppError {
    AppError::validation(format!("could not extract Word document: {error}"))
}
fn read_part(
    archive: &mut zip::ZipArchive<std::fs::File>,
    name: &str,
    remaining: &mut u64,
) -> Result<Vec<u8>> {
    let file = archive.by_name(name).map_err(fail)?;
    if file.size() > *remaining {
        return Err(fail(
            "document expands to more than the 64 MB extraction limit",
        ));
    }
    let mut data = Vec::new();
    file.take(*remaining + 1)
        .read_to_end(&mut data)
        .map_err(fail)?;
    if data.len() as u64 > *remaining {
        return Err(fail(
            "document expands to more than the 64 MB extraction limit",
        ));
    }
    *remaining -= data.len() as u64;
    Ok(data)
}
fn attr(tag: &quick_xml::events::BytesStart<'_>, name: &[u8]) -> Option<String> {
    tag.attributes()
        .filter_map(std::result::Result::ok)
        .find(|a| a.key.local_name().as_ref() == name)
        .map(|a| String::from_utf8_lossy(&a.value).to_string())
}
pub(super) fn extract(path: &Path, folder: &str) -> Result<CompleteDocument> {
    let file = std::fs::File::open(path).map_err(|e| AppError::io(path, e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(fail)?;
    let mut remaining = MAX_DOCUMENT_XML_BYTES;
    let mut parts: Vec<String> = archive
        .file_names()
        .filter(|n| {
            *n == "word/document.xml"
                || (n.starts_with("word/")
                    && (n.contains("header")
                        || n.contains("footer")
                        || n.ends_with("footnotes.xml")
                        || n.ends_with("endnotes.xml"))
                    && Path::new(n)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("xml")))
        })
        .map(str::to_owned)
        .collect();
    parts.sort_by_key(|name| (name != "word/document.xml", name.clone()));
    if !parts.iter().any(|p| p == "word/document.xml") {
        return Err(fail("document body is missing"));
    }
    let mut out = CompleteDocument { text:String::new(),page_count:None,images:vec![],warnings:vec!["Word page count is unavailable without a layout engine; explicit page breaks are retained.".into()] };
    for part in parts {
        let xml = read_part(&mut archive, &part, &mut remaining)?;
        let leaf = part.strip_prefix("word/").unwrap_or(&part);
        let rel_path = format!("word/_rels/{leaf}.rels");
        let mut relationships = HashMap::new();
        if archive.file_names().any(|name| name == rel_path) {
            let rels = read_part(&mut archive, &rel_path, &mut remaining)?;
            let mut reader = quick_xml::Reader::from_reader(rels.as_slice());
            loop {
                match reader.read_event() {
                    Ok(Event::Empty(tag) | Event::Start(tag))
                        if tag.local_name().as_ref() == b"Relationship" =>
                    {
                        if attr(&tag, b"TargetMode").as_deref() == Some("External") {
                            continue;
                        }
                        if let (Some(id), Some(target)) = (attr(&tag, b"Id"), attr(&tag, b"Target"))
                        {
                            let target = target.trim_start_matches('/');
                            let target = if target.starts_with("word/") {
                                target.to_owned()
                            } else {
                                format!("word/{target}")
                            };
                            relationships.insert(id, target);
                        }
                    }
                    Ok(Event::Eof) => break,
                    Err(e) => return Err(fail(e)),
                    _ => {}
                }
            }
        }
        if part != "word/document.xml" {
            let _ = write!(out.text, "\n\n## {leaf}\n\n");
        }
        let mut reader = quick_xml::Reader::from_reader(xml.as_slice());
        let mut paragraph = String::new();
        let mut heading = 0usize;
        let mut bullet = false;
        let mut in_text = false;
        let mut table = false;
        let mut row = String::new();
        let mut first_row = true;
        let mut cells = 0usize;
        loop {
            match reader.read_event() {
                Ok(Event::Start(tag) | Event::Empty(tag)) => match tag.local_name().as_ref() {
                    b"t" => in_text = true,
                    b"pStyle" => {
                        if let Some(style) = attr(&tag, b"val") {
                            if let Some(level) = style.to_lowercase().strip_prefix("heading") {
                                heading = level.parse::<usize>().unwrap_or(0).min(6);
                            }
                        }
                    }
                    b"numPr" => bullet = true,
                    b"tab" => paragraph.push('\t'),
                    b"br" | b"cr" => {
                        if attr(&tag, b"type").as_deref() == Some("page") {
                            paragraph.push_str("\n\n---\n\n<!-- explicit page break -->\n\n");
                        } else {
                            paragraph.push('\n');
                        }
                    }
                    b"tbl" => {
                        table = true;
                        first_row = true;
                        out.text.push('\n');
                    }
                    b"tr" => {
                        row.clear();
                        cells = 0;
                    }
                    b"blip" => {
                        if let Some(id) = attr(&tag, b"embed") {
                            let target = relationships
                                .get(&id)
                                .ok_or_else(|| fail(format!("missing image relationship {id}")))?;
                            // ZIP entries are read by exact name, never extracted to arbitrary paths.
                            let data = read_part(&mut archive, target, &mut remaining)?;
                            let ext = Path::new(target)
                                .extension()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_lowercase();
                            if !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
                                return Err(fail("invalid image extension"));
                            }
                            let n = out.images.len() + 1;
                            let image_path = format!("{folder}/images/image-{n:04}.{ext}");
                            let _ = write!(paragraph, "\n![Image {n}](../{image_path})\n");
                            out.images.push((
                                ImageMetadata {
                                    path: image_path,
                                    page: None,
                                    image_number: n,
                                },
                                data,
                            ));
                        }
                    }
                    _ => {}
                },
                Ok(Event::Text(text)) if in_text => {
                    paragraph.push_str(&text.unescape().map_err(fail)?);
                }
                Ok(Event::End(tag)) => match tag.local_name().as_ref() {
                    b"t" => in_text = false,
                    b"p" => {
                        let rendered = format!(
                            "{}{}{}",
                            "#".repeat(heading),
                            if heading > 0 {
                                " "
                            } else if bullet {
                                "- "
                            } else {
                                ""
                            },
                            paragraph
                        );
                        if table {
                            row.push_str(&rendered.replace('|', "\\|").replace('\n', "<br>"));
                            row.push_str("<br>");
                        } else {
                            out.text.push_str(&rendered);
                            out.text.push_str("\n\n");
                        }
                        paragraph.clear();
                        heading = 0;
                        bullet = false;
                    }
                    b"tc" => {
                        row.push_str(" | ");
                        cells += 1;
                    }
                    b"tr" => {
                        let _ = writeln!(out.text, "| {row}");
                        if first_row {
                            let _ = writeln!(out.text, "|{}", " --- |".repeat(cells));
                            first_row = false;
                        }
                    }
                    b"tbl" => {
                        table = false;
                        out.text.push('\n');
                    }
                    _ => {}
                },
                Ok(Event::Eof) => break,
                Err(e) => return Err(fail(e)),
                _ => {}
            }
        }
    }
    Ok(out)
}

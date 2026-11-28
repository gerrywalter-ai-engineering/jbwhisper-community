//! Deterministic, resumable import of complete source documents.
use super::{
    extract::{self, SourceKind},
    Ingested,
};
use crate::{
    config::AppConfig,
    error::{AppError, Result},
    vault::{VaultIndex, VaultRoot},
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageMetadata {
    pub path: String,
    pub page: Option<u32>,
    pub image_number: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportManifest {
    pub schema_version: u32,
    pub document_id: String,
    pub vault_id: String,
    pub original_filename: String,
    pub source_kind: String,
    pub import_date: u64,
    pub content_hash: String,
    pub source_path: String,
    pub markdown_path: String,
    pub page_count: Option<usize>,
    pub images: Vec<ImageMetadata>,
    pub warnings: Vec<String>,
    pub status: String,
    pub error: Option<String>,
}
#[derive(Debug)]
pub(crate) struct CompleteDocument {
    pub text: String,
    pub page_count: Option<usize>,
    pub images: Vec<(ImageMetadata, Vec<u8>)>,
    pub warnings: Vec<String>,
}

/// Only a successful index pass advances the durable manifest to indexed.
/// Retrying uses the same content identity, source, assets and Markdown path.
pub async fn ingest(vault: &VaultIndex, config: &AppConfig, source: &Path) -> Result<Ingested> {
    static IMPORT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _import_guard = IMPORT_LOCK.lock().await;
    let (root, store) = vault.snapshot()?;
    if store.identity()? != config.vault.effective_id()?
        || config
            .vault
            .path
            .as_ref()
            .and_then(|p| p.canonicalize().ok())
            .as_deref()
            != Some(root.path())
    {
        return Err(AppError::validation(
            "vault changed before import; retry in the selected vault",
        ));
    }
    let vault_config = config.vault.clone();
    let config = config.clone();
    let source = source.to_owned();
    let owned_root = root.clone();
    let (mut manifest, bytes) =
        tokio::task::spawn_blocking(move || prepare(&owned_root, &config, &source))
            .await
            .map_err(|error| {
                AppError::internal(format!("document extraction panicked: {error}"))
            })??;
    let scan_root = root.clone();
    let scan_store = store.clone();
    let note_path = manifest.markdown_path.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        crate::vault::indexer::scan(&scan_root, &vault_config, &scan_store)?;
        let path = scan_root.resolve(&note_path)?;
        let hash = blake3::hash(&std::fs::read(&path).map_err(|e| AppError::io(&path,e))?).to_hex().to_string();
        let record = scan_store.file_record(&note_path)?;
        if record.is_none_or(|r| r.content_hash != hash) || scan_store.chunks_for_path(&note_path)?.is_empty() {
            return Err(AppError::validation("document was stored but not indexed; check vault include rules and maximum file size, then retry"));
        }
        Ok(())
    }).await.map_err(|e| AppError::internal(format!("indexing task failed: {e}")))?;
    match outcome {
        Ok(()) => {
            manifest.status = "indexed".into();
            manifest.error = None;
        }
        Err(error) => {
            manifest.status = "failed".into();
            manifest.error = Some(format!("indexing: {error}"));
            save_manifest(&root, &manifest)?;
            return Err(error);
        }
    }
    save_manifest(&root, &manifest)?;
    let stats = store.stats()?;
    Ok(Ingested {
        path: manifest.markdown_path,
        title: manifest.original_filename,
        summary: String::new(),
        topics: vec![],
        bytes,
        vault_files: stats.files,
        vault_chunks: stats.chunks,
        embedded_chunks: stats.embedded_chunks,
        processing_status: manifest.status,
    })
}

pub(crate) fn prepare(
    root: &VaultRoot,
    config: &AppConfig,
    source: &Path,
) -> Result<(ImportManifest, usize)> {
    let kind = SourceKind::of(source)?;
    let size = std::fs::metadata(source)
        .map_err(|e| AppError::io(source, e))?
        .len();
    if size > extract::MAX_BYTES {
        return Err(AppError::validation("upload exceeds the 32 MB file limit"));
    }
    let bytes = std::fs::read(source).map_err(|e| AppError::io(source, e))?;
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let vault_id = config.vault.effective_id()?;
    let id = blake3::hash(format!("{vault_id}\0{hash}").as_bytes())
        .to_hex()
        .to_string();
    let attachment = config
        .vault
        .attachment_dir
        .to_string_lossy()
        .replace('\\', "/");
    let folder = super::ensure_folder(root, &format!("{attachment}/{id}"))?;
    super::ensure_folder(root, &format!("{folder}/images"))?;
    super::ensure_folder(root, "documents")?;
    let ext = source
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let filename = source
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let mut manifest = ImportManifest {
        schema_version: 1,
        document_id: id.clone(),
        vault_id,
        original_filename: filename,
        source_kind: kind.as_str().into(),
        import_date: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        content_hash: hash,
        source_path: format!("{folder}/source.{ext}"),
        markdown_path: format!("documents/{id}.md"),
        page_count: None,
        images: vec![],
        warnings: vec![],
        status: "extracting".into(),
        error: None,
    };
    let manifest_path = root.resolve(&format!("{folder}/ingestion.json"))?;
    if manifest_path.exists() {
        let existing: ImportManifest = serde_json::from_slice(
            &std::fs::read(&manifest_path).map_err(|e| AppError::io(&manifest_path, e))?,
        )
        .map_err(|e| AppError::validation(format!("invalid import manifest: {e}")))?;
        if existing.document_id != id || existing.content_hash != manifest.content_hash {
            return Err(AppError::validation("import identity mismatch"));
        }
        manifest = existing;
        manifest.status = "extracting".into();
        manifest.error = None;
    }
    save_manifest(root, &manifest)?;
    let result: Result<usize> = (|| {
        write_verified(root, &manifest.source_path, &bytes)?;
        let stored = root.resolve(&manifest.source_path)?;
        let extracted = complete_extract(&stored, kind, &folder)?;
        manifest.page_count = extracted.page_count;
        manifest.warnings = extracted.warnings;
        manifest.images = extracted
            .images
            .iter()
            .map(|(meta, _)| meta.clone())
            .collect();
        for (meta, bytes) in extracted.images {
            write_verified(root, &meta.path, &bytes)?;
        }
        write_verified(
            root,
            &format!("{folder}/extracted.txt"),
            extracted.text.as_bytes(),
        )?;
        let mut metadata =
            serde_json::to_value(&manifest).map_err(|e| AppError::internal(e.to_string()))?;
        if let Some(fields) = metadata.as_object_mut() {
            fields.remove("status");
            fields.remove("error");
        }
        let metadata = serde_json::to_string_pretty(&metadata)
            .map_err(|e| AppError::internal(e.to_string()))?;
        // JSON is valid YAML and preserves filenames without frontmatter injection.
        let markdown = format!(
            "---\n{metadata}\n---\n\n# {}\n\n[Original source](../{})\n\n{}",
            manifest.original_filename.replace(['\n', '\r'], " "),
            manifest.source_path,
            extracted.text
        );
        let target = root.resolve(&manifest.markdown_path)?;
        // Preserve a user-edited note on retry. The extraction remains in source/attachments.
        if !target.exists() {
            atomic_write(&target, markdown.as_bytes())?;
        }
        let bytes = std::fs::metadata(&target)
            .map_err(|e| AppError::io(&target, e))?
            .len() as usize;
        manifest.status = "indexing".into();
        save_manifest(root, &manifest)?;
        Ok(bytes)
    })();
    match result {
        Ok(bytes) => Ok((manifest, bytes)),
        Err(error) => {
            manifest.status = "failed".into();
            manifest.error = Some(format!("extraction/storage: {error}"));
            save_manifest(root, &manifest)?;
            Err(error)
        }
    }
}
fn save_manifest(root: &VaultRoot, manifest: &ImportManifest) -> Result<()> {
    let parent = Path::new(&manifest.source_path)
        .parent()
        .ok_or_else(|| AppError::internal("missing attachment directory"))?;
    let path = root.resolve(&format!(
        "{}/ingestion.json",
        parent.to_string_lossy().replace('\\', "/")
    ))?;
    let bytes =
        serde_json::to_vec_pretty(manifest).map_err(|e| AppError::internal(e.to_string()))?;
    atomic_write(&path, &bytes)
}
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| AppError::internal("missing parent"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| AppError::io(parent, e))?;
    file.write_all(bytes).map_err(|e| AppError::io(path, e))?;
    file.as_file()
        .sync_all()
        .map_err(|e| AppError::io(path, e))?;
    file.persist(path)
        .map_err(|e| AppError::io(path, e.error))?;
    Ok(())
}
fn write_verified(root: &VaultRoot, relative: &str, bytes: &[u8]) -> Result<()> {
    let path = root.resolve(relative)?;
    if path.exists() {
        let existing = std::fs::read(&path).map_err(|e| AppError::io(&path, e))?;
        if existing != bytes {
            return Err(AppError::validation(format!(
                "preserved attachment has changed: {relative}"
            )));
        }
        return Ok(());
    }
    atomic_write(&path, bytes)
}
fn complete_extract(path: &Path, kind: SourceKind, folder: &str) -> Result<CompleteDocument> {
    if kind == SourceKind::Pdf {
        return super::pdf::extract(path, folder);
    }
    if kind == SourceKind::Word {
        return super::word::extract(path, folder);
    }
    if kind == SourceKind::Image {
        image::open(path).map_err(|e| AppError::validation(format!("invalid image: {e}")))?;
        return Ok(CompleteDocument {
            text: format!(
                "![Original image](../{folder}/{})\n",
                path.file_name().unwrap_or_default().to_string_lossy()
            ),
            page_count: Some(1),
            images: vec![],
            warnings: vec![
                "Image preserved at original resolution; OCR has not been performed.".into(),
            ],
        });
    }
    match extract::extract(path)? {
        extract::Extracted::Text { text, .. } => Ok(CompleteDocument {
            text,
            page_count: None,
            images: vec![],
            warnings: vec![],
        }),
        extract::Extracted::Image { .. } => Err(AppError::internal("unexpected extraction result")),
    }
}

/// Durable import history, scoped to the selected vault and refreshed against its index.
pub fn list(vault: &VaultIndex, config: &AppConfig) -> Result<Vec<ImportManifest>> {
    let (root, store) = vault.snapshot()?;
    if store.identity()? != config.vault.effective_id()? {
        return Err(AppError::validation(
            "vault configuration changed; refresh import history",
        ));
    }
    let folder = config
        .vault
        .attachment_dir
        .to_string_lossy()
        .replace('\\', "/");
    let path = root.resolve(&folder)?;
    if !path.exists() {
        return Ok(vec![]);
    }
    let mut imports = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(|e| AppError::io(&path, e))? {
        let entry = entry.map_err(|e| AppError::io(&path, e))?;
        if !entry
            .file_type()
            .map_err(|e| AppError::io(entry.path(), e))?
            .is_dir()
        {
            continue;
        }
        let relative = format!(
            "{folder}/{}/ingestion.json",
            entry.file_name().to_string_lossy()
        );
        let path = root.resolve(&relative)?;
        if !path.exists() {
            continue;
        }
        let mut manifest: ImportManifest =
            serde_json::from_slice(&std::fs::read(&path).map_err(|e| AppError::io(&path, e))?)
                .map_err(|e| AppError::validation(format!("invalid import manifest: {e}")))?;
        if manifest.vault_id != store.identity()? {
            return Err(AppError::validation(
                "attachment belongs to a different vault",
            ));
        }
        if manifest.status == "indexed" {
            let chunks = store.chunks_for_path(&manifest.markdown_path)?;
            if chunks.is_empty() {
                manifest.status = "not_indexed".into();
            } else if store
                .chunks_missing_embeddings_for(
                    &config.vault.embedding_model,
                    &[manifest.markdown_path.clone()],
                    1,
                )?
                .is_empty()
            {
                manifest.status = "ready".into();
            } else {
                manifest.status = "embedding_pending".into();
            }
        }
        imports.push(manifest);
    }
    imports.sort_by_key(|item| std::cmp::Reverse(item.import_date));
    Ok(imports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{
        content::{Content, Operation},
        dictionary, Object, Stream,
    };
    fn pdf(path: &Path) {
        let mut doc = lopdf::Document::with_version("1.5");
        let pages = doc.new_object_id();
        let font =
            doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
        let image=doc.add_object(Stream::new(dictionary!{"Type"=>"XObject","Subtype"=>"Image","Width"=>1,"Height"=>1,"ColorSpace"=>"DeviceRGB","BitsPerComponent"=>8},vec![255,0,0]));
        let mut kids = vec![];
        for n in 1..=2 {
            let mut ops = vec![];
            for (x, y, size, text) in [
                (50, 750, 20, format!("Chapter {n}")),
                (50, 710, 12, format!("Complete paragraph on page {n}.")),
                (50, 680, 12, "- Preserve this list item.".into()),
                (50, 640, 12, "Component".into()),
                (300, 640, 12, "Risk".into()),
                (50, 620, 12, "Engine".into()),
                (300, 620, 12, "Timeout".into()),
            ] {
                ops.extend([
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec!["F1".into(), size.into()]),
                    Operation::new("Td", vec![x.into(), y.into()]),
                    Operation::new("Tj", vec![Object::string_literal(text)]),
                    Operation::new("ET", vec![]),
                ]);
            }
            ops.push(Operation::new("Do", vec!["Im1".into()]));
            let content = doc.add_object(Stream::new(
                dictionary! {},
                Content { operations: ops }.encode().unwrap(),
            ));
            let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),595.into(),842.into()],"Contents"=>content,"Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font},"XObject"=>dictionary!{"Im1"=>image}}});
            kids.push(page.into());
        }
        doc.objects.insert(
            pages,
            dictionary! {"Type"=>"Pages","Kids"=>kids,"Count"=>2}.into(),
        );
        let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }
    fn setup() -> (tempfile::TempDir, VaultRoot, AppConfig) {
        let dir = tempfile::tempdir().unwrap();
        let root = VaultRoot::new(dir.path()).unwrap();
        let mut config = AppConfig::default();
        config.vault.path = Some(dir.path().to_owned());
        (dir, root, config)
    }
    #[test]
    fn multipage_pdf_preserves_original_structure_images_and_retry_identity() {
        let (dir, root, config) = setup();
        let source = dir.path().join("fixture.pdf");
        pdf(&source);
        let original = std::fs::read(&source).unwrap();
        let (first, _) = prepare(&root, &config, &source).unwrap();
        assert_eq!(first.page_count, Some(2));
        assert_eq!(first.images.len(), 2);
        assert_eq!(
            std::fs::read(root.resolve(&first.source_path).unwrap()).unwrap(),
            original
        );
        let markdown =
            std::fs::read_to_string(root.resolve(&first.markdown_path).unwrap()).unwrap();
        for n in 1..=2 {
            assert!(markdown.contains(&format!("## Page {n}")));
            assert!(markdown.contains(&format!("### Chapter {n}")));
            assert!(markdown.contains(&format!("Complete paragraph on page {n}.")));
        }
        assert!(markdown.contains("- Preserve this list item."));
        assert!(markdown.contains("| Component | Risk |"));
        assert!(markdown.contains("| Engine | Timeout |"));
        for image in &first.images {
            assert!(root.resolve(&image.path).unwrap().is_file());
            assert!(markdown.contains(&format!("../{}", image.path)));
        }
        let (second, _) = prepare(&root, &config, &source).unwrap();
        assert_eq!(first.document_id, second.document_id);
        assert_eq!(first.import_date, second.import_date);
        assert_eq!(
            std::fs::read_dir(dir.path().join("documents"))
                .unwrap()
                .count(),
            1
        );
    }
    #[test]
    fn long_source_is_never_shortened_and_user_edit_survives_retry() {
        let (dir, root, config) = setup();
        let path = dir.path().join("long.txt");
        let text = format!(
            "{}\nFINAL SOURCE SENTENCE",
            "original wording\n".repeat(6000)
        );
        std::fs::write(&path, &text).unwrap();
        let (m, _) = prepare(&root, &config, &path).unwrap();
        let note = root.resolve(&m.markdown_path).unwrap();
        assert!(std::fs::read_to_string(&note).unwrap().contains(&text));
        std::fs::write(&note, "user edit").unwrap();
        prepare(&root, &config, &path).unwrap();
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "user edit");
        let extracted = Path::new(&m.source_path)
            .parent()
            .unwrap()
            .join("extracted.txt");
        assert_eq!(
            std::fs::read_to_string(root.resolve(&extracted.to_string_lossy()).unwrap()).unwrap(),
            text
        );
    }
    #[test]
    fn failed_extraction_is_durable_and_preserves_original() {
        let (dir, root, config) = setup();
        let source = dir.path().join("bad.pdf");
        std::fs::write(&source, b"invalid PDF").unwrap();
        assert!(prepare(&root, &config, &source).is_err());
        let entry = std::fs::read_dir(dir.path().join("attachments"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let m: ImportManifest =
            serde_json::from_slice(&std::fs::read(entry.join("ingestion.json")).unwrap()).unwrap();
        assert_eq!(m.status, "failed");
        assert!(m.error.is_some());
        assert_eq!(
            std::fs::read(entry.join("source.pdf")).unwrap(),
            b"invalid PDF"
        );
    }
}

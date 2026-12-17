//! Bringing PDFs into the local library.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, anyhow};

use crate::db::{Db, Document, now_unix};

/// Import a PDF from anywhere on disk into the managed library.
pub fn import_pdf_file(
    path: &Path,
    library_dir: &Path,
    db: &Db,
    bucket: Option<&str>,
) -> Result<Document> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("file name is not valid UTF-8"))?
        .to_string();
    import_pdf_bytes(bytes, &file_name, library_dir, db, None, bucket)
}

/// Store PDF bytes in the library and register the document in the database.
///
/// The content hash is the document id, so importing the same file twice (or
/// downloading an already-synced copy) is a no-op that returns the same row.
pub fn import_pdf_bytes(
    bytes: Vec<u8>,
    file_name: &str,
    library_dir: &Path,
    db: &Db,
    remote_key: Option<String>,
    bucket: Option<&str>,
) -> Result<Document> {
    let id = sha256_hex(&bytes);
    let target: PathBuf = library_dir.join(format!("{id}.pdf"));
    if !target.exists() {
        let temporary = library_dir.join(format!(
            ".{id}.{}.{}.pdf.part",
            std::process::id(),
            NEXT_STAGING.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&temporary, &bytes)
            .with_context(|| format!("writing {}", temporary.display()))?;
        std::fs::rename(&temporary, &target)
            .with_context(|| format!("moving into {}", target.display()))?;
    }
    register_document(id, &target, bytes, file_name, db, remote_key, bucket)
}

/// Register a PDF that already lives at `local_path` - a file inside a mounted
/// bucket - without copying it into the library. The mount is the storage, so
/// the document opens in place.
pub fn import_pdf_reference(
    bytes: Vec<u8>,
    local_path: &Path,
    file_name: &str,
    db: &Db,
    remote_key: Option<String>,
    bucket: Option<&str>,
) -> Result<Document> {
    let id = sha256_hex(&bytes);
    register_document(id, local_path, bytes, file_name, db, remote_key, bucket)
}

fn register_document(
    id: String,
    local_path: &Path,
    bytes: Vec<u8>,
    file_name: &str,
    db: &Db,
    remote_key: Option<String>,
    bucket: Option<&str>,
) -> Result<Document> {
    // Re-importing an existing document must not overwrite the title (or
    // reading state) derived from its original file name with the hash name.
    if let Some(mut existing) = db.get_document(&id)? {
        if existing.remote_key.is_none()
            && let Some(key) = remote_key
        {
            db.set_remote_key(&id, Some(&key), bucket)?;
            existing.remote_key = Some(key);
            existing.bucket = bucket.map(str::to_string);
        }
        // The old copy may have been removed: point the document at the file
        // we just found (or wrote) so it can be opened and synced again.
        if !Path::new(&existing.local_path).exists() {
            db.set_local_path(&id, local_path)?;
            existing.local_path = local_path.to_string_lossy().to_string();
        }
        return Ok(existing);
    }

    let size_bytes = bytes.len() as u64;
    let page_count = hayro::hayro_syntax::Pdf::new(bytes)
        .ok()
        .map(|pdf| pdf.pages().len() as u32);
    let now = now_unix();
    let document = Document {
        id,
        title: title_from_file_name(file_name),
        file_name: file_name.to_string(),
        local_path: local_path.to_string_lossy().to_string(),
        size_bytes,
        page_count,
        remote_key,
        bucket: bucket.map(str::to_string),
        created_at: now,
        updated_at: now,
        last_opened_at: None,
    };
    db.upsert_document(&document)?;
    Ok(document)
}

/// Distinguishes staging files written for the same content at the same time:
/// two bucket objects with identical bytes can import concurrently.
static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub fn title_from_file_name(file_name: &str) -> String {
    let stem = file_name
        .strip_suffix(".pdf")
        .or_else(|| file_name.strip_suffix(".PDF"))
        .unwrap_or(file_name);
    let title = stem.replace(['_', '-'], " ");
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        "Untitled".to_string()
    } else {
        title
    }
}

/// Turn user input into a document name that is safe to use as a display title
/// and as a bucket object name. The `.pdf` suffix is optional in the input and
/// the text is kept exactly as typed (casing and punctuation included); only
/// path separators and control characters are replaced, since the name also
/// becomes a file name.
pub fn normalize_document_name(input: &str) -> String {
    let trimmed = input.trim();
    let stem = match trimmed.rsplit_once('.') {
        Some((stem, extension)) if extension.eq_ignore_ascii_case("pdf") => stem,
        _ => trimmed,
    };

    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\') {
                ' '
            } else {
                c
            }
        })
        .collect();

    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a one-page PDF with a valid cross-reference table.
    fn tiny_pdf() -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
        }
        let xref_offset = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn imports_a_pdf_once() {
        let db = Db::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.pdf");
        std::fs::write(&path, tiny_pdf()).unwrap();

        let first = import_pdf_file(&path, dir.path(), &db, None).unwrap();
        let second = import_pdf_file(&path, dir.path(), &db, None).unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(first.page_count, Some(1));
        assert!(Path::new(&first.local_path).exists());
        assert_eq!(db.list_library(None).unwrap().len(), 1);
    }

    #[test]
    fn reimport_keeps_the_existing_title() {
        let db = Db::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let bytes = tiny_pdf();

        let first = import_pdf_bytes(
            bytes.clone(),
            "attention_is_all_you_need.pdf",
            dir.path(),
            &db,
            None,
            None,
        )
        .unwrap();
        let second = import_pdf_bytes(bytes, "4f2a9c1e.pdf", dir.path(), &db, None, None).unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(second.title, "attention is all you need");
        assert_eq!(db.list_library(None).unwrap().len(), 1);
    }

    #[test]
    fn a_mounted_file_is_registered_in_place() {
        let db = Db::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mount");
        std::fs::create_dir_all(&mount).unwrap();
        let path = mount.join("book.pdf");
        let bytes = tiny_pdf();
        std::fs::write(&path, &bytes).unwrap();

        let document = import_pdf_reference(
            bytes,
            &path,
            "book.pdf",
            &db,
            Some("book.pdf".into()),
            Some("mount:/mnt"),
        )
        .unwrap();

        assert_eq!(document.local_path, path.to_string_lossy());
        assert_eq!(document.remote_key.as_deref(), Some("book.pdf"));
        assert_eq!(document.bucket.as_deref(), Some("mount:/mnt"));
        assert_eq!(db.list_library(None).unwrap().len(), 1);
    }

    #[test]
    fn reimport_repairs_a_missing_local_file() {
        let db = Db::open_in_memory().unwrap();
        let first_dir = tempfile::tempdir().unwrap();
        let second_dir = tempfile::tempdir().unwrap();
        let bytes = tiny_pdf();
        let first =
            import_pdf_bytes(bytes.clone(), "a.pdf", first_dir.path(), &db, None, None).unwrap();
        std::fs::remove_file(&first.local_path).unwrap();

        let second = import_pdf_bytes(bytes, "a.pdf", second_dir.path(), &db, None, None).unwrap();

        assert_eq!(second.id, first.id);
        assert_eq!(
            second.local_path,
            second_dir
                .path()
                .join(format!("{}.pdf", first.id))
                .to_string_lossy()
        );
        assert!(Path::new(&second.local_path).exists());
    }

    #[test]
    fn hashing_is_stable() {
        assert_eq!(
            sha256_hex(b"genesis"),
            "aeebad4a796fcc2e15dc4c6061b45ed9b373f26adfc798ca7d2d8cc58182718e"
        );
    }

    #[test]
    fn titles_are_humanized() {
        assert_eq!(
            title_from_file_name("attention_is_all_you_need.pdf"),
            "attention is all you need"
        );
        assert_eq!(title_from_file_name("clean-code.pdf"), "clean code");
        assert_eq!(title_from_file_name(".pdf"), "Untitled");
    }

    #[test]
    fn document_names_are_cleaned_up() {
        assert_eq!(normalize_document_name("  My Book.pdf "), "My Book");
        assert_eq!(normalize_document_name("a/b: c"), "a b: c");
        assert_eq!(
            normalize_document_name("attention is all you need"),
            "attention is all you need"
        );
        assert_eq!(
            normalize_document_name("attention_is_all_you_need.pdf"),
            "attention_is_all_you_need"
        );
        assert_eq!(
            normalize_document_name("the PDF handbook"),
            "the PDF handbook"
        );
        assert_eq!(
            normalize_document_name("(Draft) don't panic!"),
            "(Draft) don't panic!"
        );
        assert_eq!(normalize_document_name("   "), "");
    }
}

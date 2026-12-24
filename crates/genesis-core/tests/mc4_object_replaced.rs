use std::path::PathBuf;

use genesis_core::{
    config::BucketConfig,
    db::{Db, Document},
    library::{Library, LibraryEvent, LibraryEvents, LibraryPaths},
};
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    mount: PathBuf,
    library: Library,
    events: LibraryEvents,
    runtime: tokio::runtime::Runtime,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let mount = root.path().join("bucket");
    let library_dir = root.path().join("library");
    let covers_dir = root.path().join("covers");
    std::fs::create_dir_all(&mount).unwrap();
    std::fs::create_dir_all(&library_dir).unwrap();
    std::fs::create_dir_all(&covers_dir).unwrap();

    let config = BucketConfig {
        mount: true,
        mount_path: mount.display().to_string(),
        ..Default::default()
    };
    let (library, events) = Library::open(
        Db::open_in_memory().unwrap(),
        LibraryPaths::new(library_dir, covers_dir),
        config,
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    Fixture {
        _root: root,
        mount,
        library,
        events,
        runtime,
    }
}

fn sync(fixture: &mut Fixture) {
    fixture.library.sync();
    loop {
        match fixture.runtime.block_on(fixture.events.next()) {
            Some(LibraryEvent::Finished(summary)) => {
                assert_eq!(summary.failed, 0, "sync reported failed transfers");
                return;
            }
            Some(LibraryEvent::Failed(_)) => panic!("bucket sync failed"),
            None => panic!("library event stream ended before sync finished"),
            Some(_) => {}
        }
    }
}

fn sample_pdf(label: &str) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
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
    out.extend_from_slice(label.as_bytes());
    out
}

fn import_and_replace_bucket_object() -> (Fixture, Document, String) {
    let mut fixture = fixture();
    let input = fixture._root.path().join("a.pdf");
    let original_bytes = sample_pdf("original-content");
    std::fs::write(&input, &original_bytes).unwrap();
    let original = fixture.library.import_file(&input).unwrap();

    // First sync uploads document A under a.pdf.
    sync(&mut fixture);
    let uploaded = fixture
        .library
        .entries()
        .unwrap()
        .into_iter()
        .find(|entry| entry.document.id == original.id)
        .unwrap()
        .document;
    assert_eq!(uploaded.remote_key.as_deref(), Some("a.pdf"));

    // Model-checker objectReplaced: same key, different PDF and byte size.
    let replacement_bytes = sample_pdf("replacement-content-with-a-different-size");
    assert_ne!(replacement_bytes.len(), original_bytes.len());
    std::fs::write(fixture.mount.join("a.pdf"), &replacement_bytes).unwrap();
    sync(&mut fixture);

    let entries = fixture.library.entries().unwrap();
    assert_eq!(
        entries.len(),
        2,
        "the replacement should be registered as document B"
    );
    let replacement = entries
        .iter()
        .find(|entry| entry.document.id != original.id)
        .expect("sync should register the replacement as a second document");
    assert_eq!(
        replacement.document.size_bytes,
        replacement_bytes.len() as u64
    );
    assert_eq!(replacement.document.remote_key.as_deref(), Some("a.pdf"));

    (fixture, original, replacement.document.id.clone())
}

#[test]
fn replacing_a_bucket_object_does_not_double_bind_its_remote_key() {
    let (fixture, _, _) = import_and_replace_bucket_object();
    let owners: Vec<_> = fixture
        .library
        .entries()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.document.remote_key.as_deref() == Some("a.pdf"))
        .map(|entry| entry.document.id)
        .collect();

    assert!(
        owners.len() <= 1,
        "replacement sync double-bound a.pdf to {} live documents: {:?}",
        owners.len(),
        owners
    );
}

#[test]
fn removing_the_previous_owner_does_not_leave_a_live_document_without_its_object() {
    let (mut fixture, original, replacement_id) = import_and_replace_bucket_object();

    fixture.library.remove(&original.id).unwrap();
    // Library::remove queues the deletion worker; a following sync command is
    // ordered after it on the worker channel and gives this test a completion
    // event after the deletion has run.
    sync(&mut fixture);

    let entries = fixture.library.entries().unwrap();
    assert!(
        entries.iter().all(|entry| entry.document.id != original.id),
        "the previous document should have been removed"
    );
    let replacement = entries
        .iter()
        .find(|entry| entry.document.id == replacement_id)
        .expect("the replacement document should remain live");
    assert_eq!(replacement.document.remote_key.as_deref(), Some("a.pdf"));

    for entry in entries {
        if let Some(remote_key) = entry.document.remote_key.as_deref() {
            assert!(
                fixture.mount.join(remote_key).is_file(),
                "live document {} still references remote key {remote_key}, but its bucket object was deleted",
                entry.document.id
            );
        }
    }
}

#[test]
fn a_following_sync_keeps_the_replacement_as_the_single_owner() {
    let (mut fixture, original, replacement_id) = import_and_replace_bucket_object();

    // A second sync must not re-bind a.pdf to the superseded owner. That owner
    // is keyless again and would otherwise be re-uploaded under its file name;
    // the listing must reserve a.pdf so the upload is disambiguated instead.
    sync(&mut fixture);

    let entries = fixture.library.entries().unwrap();
    let owners: Vec<_> = entries
        .iter()
        .filter(|entry| entry.document.remote_key.as_deref() == Some("a.pdf"))
        .collect();
    assert_eq!(
        owners.len(),
        1,
        "a second sync must not create a second owner of a.pdf: {:?}",
        owners
            .iter()
            .map(|entry| entry.document.id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(owners[0].document.id, replacement_id);
    assert_ne!(owners[0].document.id, original.id);
    assert!(
        fixture.mount.join("a.pdf").is_file(),
        "the replacement object must still be in the bucket"
    );
}

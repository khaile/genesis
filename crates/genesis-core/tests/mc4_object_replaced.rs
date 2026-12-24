//! Regression tests for MC-4: a replaced bucket object must not bind one
//! bucket key to two live documents.
//!
//! The confirmed bug (Entry 4 of `.specular-output/confirmed-bugs.md`) is the
//! model-checker counterexample `objectReplaced` twice followed by a `syncRun`
//! that lists etag `c3` / size 3 and registers `c3` beside `c1` (state 9 of
//! `spec/output/inv-runs/sync_record_integrity__RemoteKeyUnique.out`): two
//! live documents end up with `remote_key = "a.pdf"`, and removing the first
//! deletes the bucket object the second still points at.
//!
//! The repository has no runnable model-replay or property-test harness, so
//! these tests reproduce the same step sequence through the public `Library`
//! API against a mounted bucket: import `a.pdf`, sync (upload), overwrite
//! `a.pdf` with a different PDF of a different size (the `objectReplaced`
//! fault), sync again, then remove the original document and let the
//! deletion worker run.

use std::path::PathBuf;

use genesis_core::{
    config::BucketConfig,
    db::{Db, Document},
    library::{Library, LibraryEvent, LibraryEvents, LibraryPaths},
};
use tempfile::TempDir;

struct Fixture {
    root: TempDir,
    mount: PathBuf,
    db: Db,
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
    let db = Db::open_in_memory().unwrap();
    let (library, events) = Library::open(
        db.clone(),
        LibraryPaths::new(library_dir, covers_dir),
        config,
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    Fixture {
        root,
        mount,
        db,
        library,
        events,
        runtime,
    }
}

/// Queue a sync and wait for the worker to finish it. Commands are handled in
/// order, so any deletion queued before the sync has already run when this
/// returns.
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

/// All document rows in the database, including rows whose local file is gone
/// (`Library::entries` hides those, which would mask a dangling binding).
fn all_documents(fixture: &Fixture) -> Vec<Document> {
    fixture
        .db
        .list_library(None)
        .unwrap()
        .into_iter()
        .map(|entry| entry.document)
        .collect()
}

/// Reproduce the MC-4 step sequence: import `a.pdf`, upload it, replace the
/// bucket object with a different PDF of a different size, sync again.
///
/// Returns the fixture, the original document A, and document B registered for
/// the replacement bytes.
fn import_and_replace_bucket_object() -> (Fixture, Document, String) {
    let mut fixture = fixture();
    let input = fixture.root.path().join("a.pdf");
    let original_bytes = sample_pdf("original-content");
    std::fs::write(&input, &original_bytes).unwrap();
    let original = fixture.library.import_file(&input).unwrap();

    // Step 1: the first sync uploads document A, which owns bucket key a.pdf.
    sync(&mut fixture);
    let uploaded = fixture
        .db
        .get_document(&original.id)
        .unwrap()
        .expect("document A should still exist after its upload");
    assert_eq!(uploaded.remote_key.as_deref(), Some("a.pdf"));
    assert!(fixture.mount.join("a.pdf").is_file());

    // Step 2: model-checker `objectReplaced`: an external writer replaces
    // a.pdf in the bucket with a different PDF of a different byte size.
    let replacement_bytes = sample_pdf("replacement-content-with-a-different-size");
    assert_ne!(replacement_bytes.len(), original_bytes.len());
    std::fs::write(fixture.mount.join("a.pdf"), &replacement_bytes).unwrap();

    // Step 3: the next sync sees the changed object and registers the
    // replacement bytes as a new document B.
    sync(&mut fixture);

    let documents = all_documents(&fixture);
    assert_eq!(
        documents.len(),
        2,
        "the replacement should be registered as document B while A stays live"
    );
    let replacement = documents
        .iter()
        .find(|document| document.id != original.id)
        .expect("sync should register the replacement as a second document");
    assert_eq!(replacement.size_bytes, replacement_bytes.len() as u64);
    assert_eq!(replacement.remote_key.as_deref(), Some("a.pdf"));

    (fixture, original, replacement.id.clone())
}

/// (a) Invariant test: after the replacement sync, at most one live document
/// may have `remote_key == "a.pdf"` (the `RemoteKeyUnique` invariant).
#[test]
fn replacement_sync_leaves_at_most_one_live_owner_of_the_bucket_key() {
    let (fixture, _, _) = import_and_replace_bucket_object();
    let owners: Vec<_> = all_documents(&fixture)
        .into_iter()
        .filter(|document| document.remote_key.as_deref() == Some("a.pdf"))
        .map(|document| document.id)
        .collect();

    assert!(
        owners.len() <= 1,
        "replacement sync bound a.pdf to {} live documents (MC-4 double-bind): {:?}",
        owners.len(),
        owners
    );
}

/// (b) End-to-end test: after removing document A and running the deletion
/// worker, every live document that has a `remote_key` must still have a
/// backing object in the bucket.
#[test]
fn removing_the_previous_owner_keeps_a_backing_object_for_every_live_binding() {
    let (mut fixture, original, replacement_id) = import_and_replace_bucket_object();

    // Step 4: removing A tombstones a.pdf and queues the deletion worker.
    fixture.library.remove(&original.id).unwrap();
    // The deletion command is queued before this sync command, so the worker
    // runs it first and then emits the sync's Finished event.
    sync(&mut fixture);

    let documents = all_documents(&fixture);
    assert!(
        documents.iter().all(|document| document.id != original.id),
        "the original document should have been removed from the library"
    );
    let survivor = documents
        .iter()
        .find(|document| document.id == replacement_id)
        .expect("the replacement document should remain in the library");
    assert_eq!(
        survivor.remote_key.as_deref(),
        Some("a.pdf"),
        "the surviving document should keep its bucket key"
    );

    let dangling: Vec<String> = documents
        .iter()
        .filter_map(|document| {
            let key = document.remote_key.as_deref()?;
            (!fixture.mount.join(key).is_file()).then(|| format!("{} -> {key}", document.id))
        })
        .collect();
    assert!(
        dangling.is_empty(),
        "live documents still reference a remote_key with no backing bucket object \
         (MC-4 double-bind): {dangling:?}"
    );
}

/// A second sync must not re-bind a.pdf to the superseded owner. That owner is
/// keyless again and would otherwise be re-uploaded under its file name; the
/// listing must reserve a.pdf so the upload is disambiguated instead.
#[test]
fn a_following_sync_keeps_the_replacement_as_the_single_owner() {
    let (mut fixture, original, replacement_id) = import_and_replace_bucket_object();

    sync(&mut fixture);

    let documents = all_documents(&fixture);
    let owners: Vec<_> = documents
        .iter()
        .filter(|document| document.remote_key.as_deref() == Some("a.pdf"))
        .collect();
    assert_eq!(
        owners.len(),
        1,
        "a second sync must not create a second owner of a.pdf: {:?}",
        owners
            .iter()
            .map(|document| document.id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(owners[0].id, replacement_id);
    assert_ne!(owners[0].id, original.id);
    assert!(
        fixture.mount.join("a.pdf").is_file(),
        "the replacement object must still be in the bucket"
    );
}

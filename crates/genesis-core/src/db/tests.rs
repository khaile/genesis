use super::*;

fn sample_document(id: &str) -> Document {
    Document {
        id: id.to_string(),
        title: "Sample".to_string(),
        file_name: "sample.pdf".to_string(),
        local_path: format!("/tmp/{id}.pdf"),
        size_bytes: 1234,
        page_count: Some(10),
        remote_key: None,
        bucket: None,
        created_at: 1,
        updated_at: 1,
        last_opened_at: None,
    }
}

#[test]
fn documents_and_reading_positions_round_trip() {
    let db = Db::open_in_memory().unwrap();
    let doc = sample_document("abc");
    db.upsert_document(&doc).unwrap();
    assert_eq!(db.get_document("abc").unwrap(), Some(doc));

    db.save_reading_state("abc", 7, 1.5).unwrap();
    let state = db.reading_state("abc").unwrap();
    assert_eq!(state.page, 7);
    assert_eq!(state.zoom, 1.5);

    db.touch_opened("abc").unwrap();
    let library = db.list_library(None).unwrap();
    assert_eq!(library.len(), 1);
    assert_eq!(library[0].reading.page, 7);
    assert!(library[0].document.last_opened_at.is_some());
}

#[test]
fn settings_and_sync_state_round_trip() {
    let db = Db::open_in_memory().unwrap();
    assert_eq!(db.setting("bucket").unwrap(), None);
    db.set_setting("bucket", "user/books").unwrap();
    assert_eq!(db.setting("bucket").unwrap().as_deref(), Some("user/books"));

    // Sync records are only meaningful for a file the library still has.
    let mut document = sample_document("abc");
    document.local_path = "/tmp/a.pdf".to_string();
    db.upsert_document(&document).unwrap();
    db.record_sync(
        "s3:test/books",
        "books/a.pdf",
        "etag-1",
        42,
        Path::new("/tmp/a.pdf"),
    )
    .unwrap();
    let record = db
        .sync_record("s3:test/books", "books/a.pdf")
        .unwrap()
        .unwrap();
    assert_eq!(record.etag, "etag-1");
    assert_eq!(record.size_bytes, 42);
}

#[test]
fn deleted_objects_persist_until_cleared() {
    let db = Db::open_in_memory().unwrap();
    assert!(db.deleted_objects("s3:test/books").unwrap().is_empty());

    let mut document = sample_document("abc");
    document.remote_key = Some("books/a.pdf".to_string());
    document.bucket = Some("s3:test/books".to_string());
    db.upsert_document(&document).unwrap();
    let removed = db.remove_document_and_mark_deleted("abc").unwrap().unwrap();
    assert_eq!(removed.keys, vec!["books/a.pdf".to_string()]);
    assert_eq!(
        db.deleted_objects("s3:test/books").unwrap(),
        vec!["books/a.pdf".to_string()]
    );
    assert!(db.deleted_objects("s3:other/books").unwrap().is_empty());

    db.complete_object_deletion("s3:test/books", "books/a.pdf")
        .unwrap();
    assert!(db.deleted_objects("s3:test/books").unwrap().is_empty());
}

#[test]
fn renaming_updates_the_document_and_tracks_the_bucket_move() {
    let db = Db::open_in_memory().unwrap();
    let mut document = sample_document("abc");
    document.remote_key = Some("pdfs/old.pdf".to_string());
    document.bucket = Some("s3:test/books".to_string());
    db.upsert_document(&document).unwrap();

    db.rename_document_and_queue(
        "abc",
        "New title",
        "New title.pdf",
        Some("pdfs/New title.pdf"),
    )
    .unwrap();
    let document = db.get_document("abc").unwrap().unwrap();
    assert_eq!(document.title, "New title");
    assert_eq!(document.file_name, "New title.pdf");
    assert_eq!(
        db.pending_rename("abc").unwrap(),
        Some(("pdfs/old.pdf".to_string(), "pdfs/New title.pdf".to_string()))
    );
    assert_eq!(db.pending_renames("s3:test/books").unwrap().len(), 1);
    assert!(db.pending_renames("s3:other/books").unwrap().is_empty());

    db.clear_pending_rename("abc").unwrap();
    assert!(db.pending_rename("abc").unwrap().is_none());

    db.rename_document_and_queue("abc", "New title", "New title.pdf", Some("pdfs/new.pdf"))
        .unwrap();
    db.remove_document_and_mark_deleted("abc").unwrap();
    assert!(db.pending_renames("s3:test/books").unwrap().is_empty());
}

#[test]
fn a_newer_rename_target_survives_an_in_flight_bucket_move() {
    let db = Db::open_in_memory().unwrap();
    let mut document = sample_document("abc");
    document.remote_key = Some("pdfs/a.pdf".to_string());
    db.upsert_document(&document).unwrap();

    db.rename_document_and_queue("abc", "B", "B.pdf", Some("pdfs/B.pdf"))
        .unwrap();
    // The user asks for another name while the first move is in flight.
    db.rename_document_and_queue("abc", "C", "C.pdf", Some("pdfs/C.pdf"))
        .unwrap();

    db.finish_rename(
        "abc",
        "s3:test/books",
        "pdfs/a.pdf",
        "pdfs/B.pdf",
        "etag",
        99,
    )
    .unwrap();

    let document = db.get_document("abc").unwrap().unwrap();
    assert_eq!(document.remote_key.as_deref(), Some("pdfs/B.pdf"));
    assert_eq!(
        db.pending_rename("abc").unwrap(),
        Some(("pdfs/B.pdf".to_string(), "pdfs/C.pdf".to_string())),
        "the newer target continues from the object that now exists"
    );
}

#[test]
fn renaming_back_records_the_return_trip() {
    let db = Db::open_in_memory().unwrap();
    let mut document = sample_document("abc");
    document.title = "A".to_string();
    document.file_name = "A.pdf".to_string();
    document.remote_key = Some("pdfs/A.pdf".to_string());
    db.upsert_document(&document).unwrap();

    db.rename_document_and_queue("abc", "B", "B.pdf", Some("pdfs/B.pdf"))
        .unwrap();
    db.rename_document_and_queue("abc", "A", "A.pdf", Some("pdfs/A.pdf"))
        .unwrap();

    assert_eq!(
        db.pending_rename("abc").unwrap(),
        Some(("pdfs/B.pdf".to_string(), "pdfs/A.pdf".to_string())),
        "the move back starts from the key the in-flight move will produce"
    );
}

#[test]
fn bookmarks_toggle_and_cascade() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();

    assert!(db.bookmarks("abc").unwrap().is_empty());
    assert!(db.toggle_bookmark("abc", 3).unwrap());
    assert!(db.is_bookmarked("abc", 3).unwrap());
    assert!(!db.toggle_bookmark("abc", 3).unwrap());
    assert!(!db.is_bookmarked("abc", 3).unwrap());

    assert!(db.toggle_bookmark("abc", 7).unwrap());
    assert_eq!(db.bookmarks("abc").unwrap().len(), 1);
    db.remove_document_and_mark_deleted("abc").unwrap();
    assert!(db.bookmarks("abc").unwrap().is_empty());
}

#[test]
fn deleting_a_document_cascades_to_reading_state() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.save_reading_state("abc", 2, 1.0).unwrap();
    db.remove_document_and_mark_deleted("abc").unwrap();
    assert_eq!(db.reading_state("abc").unwrap().page, 0);
}

#[test]
fn a_bucket_view_includes_documents_shared_through_the_sync_journal() {
    let db = Db::open_in_memory().unwrap();
    let mut document = sample_document("abc");
    document.bucket = Some("s3:test/books".into());
    document.remote_key = Some("pdfs/a.pdf".into());
    let local_path = document.local_path.clone();
    db.upsert_document(&document).unwrap();
    db.record_sync(
        "mount:/mnt/books",
        "a.pdf",
        "etag",
        1234,
        Path::new(&local_path),
    )
    .unwrap();

    // The home bucket lists the document itself.
    assert_eq!(db.list_library(Some("s3:test/books")).unwrap().len(), 1);
    // The mounted bucket lists it through the sync record for the same file.
    assert_eq!(db.list_library(Some("mount:/mnt/books")).unwrap().len(), 1);
    assert!(db.list_library(Some("s3:other/books")).unwrap().is_empty());

    // A sync record whose document is gone no longer counts as synced.
    db.record_sync(
        "mount:/mnt/books",
        "gone.pdf",
        "etag",
        1,
        Path::new("/tmp/gone.pdf"),
    )
    .unwrap();
    assert_eq!(db.list_library(Some("mount:/mnt/books")).unwrap().len(), 1);
    assert!(
        db.sync_record("mount:/mnt/books", "gone.pdf")
            .unwrap()
            .is_none()
    );
}

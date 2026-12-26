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
fn removing_a_document_tombstones_its_in_flight_upload_key() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();

    assert!(db.begin_upload("abc", scope, "pdfs/abc.pdf").unwrap());
    let removed = db.remove_document_and_mark_deleted("abc").unwrap().unwrap();

    assert_eq!(removed.keys, vec!["pdfs/abc.pdf".to_string()]);
    assert_eq!(
        db.deleted_objects(scope).unwrap(),
        vec!["pdfs/abc.pdf".to_string()]
    );
    let pending: i64 = db
        .lock()
        .query_row("SELECT COUNT(*) FROM pending_uploads", [], |row| row.get(0))
        .unwrap();
    assert_eq!(pending, 0, "removal must drop the upload journal row");
}

#[test]
fn recording_an_upload_after_the_document_was_removed_changes_nothing() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    assert!(db.begin_upload("abc", scope, "pdfs/abc.pdf").unwrap());
    db.remove_document_and_mark_deleted("abc").unwrap();

    assert!(
        !db.record_upload("abc", scope, "pdfs/abc.pdf", "etag", 1234)
            .unwrap(),
        "an upload whose document is gone must not be recorded"
    );
    assert!(db.get_document("abc").unwrap().is_none());
    assert!(db.sync_record(scope, "pdfs/abc.pdf").unwrap().is_none());
    assert_eq!(
        db.deleted_objects(scope).unwrap(),
        vec!["pdfs/abc.pdf".to_string()]
    );
    assert!(
        !db.begin_upload("abc", scope, "pdfs/abc.pdf").unwrap(),
        "an upload must not start for a removed document"
    );
}

#[test]
fn cancelling_an_upload_leaves_no_tombstone_behind() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    assert!(db.begin_upload("abc", scope, "pdfs/abc.pdf").unwrap());
    db.cancel_upload("abc", "pdfs/abc.pdf").unwrap();

    let removed = db.remove_document_and_mark_deleted("abc").unwrap().unwrap();
    assert!(removed.keys.is_empty());
    assert!(db.deleted_objects(scope).unwrap().is_empty());
}

#[test]
fn removal_does_not_tombstone_a_key_another_live_document_owns() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut keeper = sample_document("keeper");
    keeper.remote_key = Some("pdfs/a.pdf".to_string());
    keeper.bucket = Some(scope.to_string());
    db.upsert_document(&keeper).unwrap();

    let mut doomed = sample_document("doomed");
    doomed.remote_key = Some("pdfs/b.pdf".to_string());
    doomed.bucket = Some(scope.to_string());
    db.upsert_document(&doomed).unwrap();

    // The move is journaled but has not touched the bucket yet, so the wanted
    // key still names the keeper's object.
    db.rename_document_and_queue(&doomed.id, "a", "a.pdf", Some("pdfs/a.pdf"))
        .unwrap();
    assert_eq!(
        db.pending_rename(&doomed.id).unwrap(),
        Some(("pdfs/b.pdf".to_string(), "pdfs/a.pdf".to_string()))
    );

    let removed = db
        .remove_document_and_mark_deleted(&doomed.id)
        .unwrap()
        .unwrap();
    assert_eq!(removed.keys, vec!["pdfs/b.pdf".to_string()]);
    assert_eq!(
        db.deleted_objects(scope).unwrap(),
        vec!["pdfs/b.pdf".to_string()]
    );
    let keeper_after = db.get_document(&keeper.id).unwrap().unwrap();
    assert_eq!(keeper_after.remote_key.as_deref(), Some("pdfs/a.pdf"));
    assert!(db.pending_rename(&doomed.id).unwrap().is_none());
}

#[test]
fn removal_tombstones_every_object_that_holds_the_documents_bytes() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut paper = sample_document("paper");
    paper.local_path = "/tmp/paper.pdf".to_string();
    paper.remote_key = Some("pdfs/paper.pdf".to_string());
    paper.bucket = Some(scope.to_string());
    db.upsert_document(&paper).unwrap();
    let mut keeper = sample_document("keeper");
    keeper.local_path = "/tmp/keeper.pdf".to_string();
    keeper.remote_key = Some("pdfs/keeper.pdf".to_string());
    keeper.bucket = Some(scope.to_string());
    db.upsert_document(&keeper).unwrap();

    // One document is identified by its content, so a second object with the
    // same bytes (another device's `paper copy.pdf`) is a sync record for the
    // same local file. The same file may also live in another bucket.
    for key in ["pdfs/paper.pdf", "pdfs/paper copy.pdf"] {
        db.record_sync(scope, key, "etag", 1234, Path::new("/tmp/paper.pdf"))
            .unwrap();
    }
    db.record_sync(
        scope,
        "pdfs/keeper.pdf",
        "etag",
        99,
        Path::new("/tmp/keeper.pdf"),
    )
    .unwrap();
    db.record_sync(
        "s3:other/books",
        "elsewhere/paper.pdf",
        "etag",
        1234,
        Path::new("/tmp/paper.pdf"),
    )
    .unwrap();

    let removed = db
        .remove_document_and_mark_deleted(&paper.id)
        .unwrap()
        .unwrap();
    assert_eq!(
        removed.keys,
        vec![
            "pdfs/paper copy.pdf".to_string(),
            "pdfs/paper.pdf".to_string()
        ],
        "the caller deletes every copy in the document's own bucket"
    );
    assert_eq!(
        db.deleted_objects(scope).unwrap(),
        vec![
            "pdfs/paper copy.pdf".to_string(),
            "pdfs/paper.pdf".to_string()
        ]
    );
    assert_eq!(
        db.deleted_objects("s3:other/books").unwrap(),
        vec!["elsewhere/paper.pdf".to_string()],
        "a copy in another bucket would re-import the document too"
    );
    assert!(
        !db.deleted_objects(scope)
            .unwrap()
            .contains(&"pdfs/keeper.pdf".to_string())
    );
    assert_eq!(
        db.get_document(&keeper.id)
            .unwrap()
            .unwrap()
            .remote_key
            .as_deref(),
        Some("pdfs/keeper.pdf")
    );
}

#[test]
fn removal_keeps_an_aliased_object_another_live_document_owns() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut paper = sample_document("paper");
    paper.local_path = "/tmp/paper.pdf".to_string();
    paper.remote_key = Some("pdfs/paper.pdf".to_string());
    paper.bucket = Some(scope.to_string());
    db.upsert_document(&paper).unwrap();
    for key in ["pdfs/paper.pdf", "pdfs/alias.pdf"] {
        db.record_sync(scope, key, "etag", 1234, Path::new("/tmp/paper.pdf"))
            .unwrap();
    }

    // The aliased key changed owner after it was recorded for the removed row.
    let mut keeper = sample_document("keeper");
    keeper.local_path = "/tmp/keeper.pdf".to_string();
    keeper.remote_key = Some("pdfs/alias.pdf".to_string());
    keeper.bucket = Some(scope.to_string());
    db.upsert_document(&keeper).unwrap();

    let removed = db
        .remove_document_and_mark_deleted(&paper.id)
        .unwrap()
        .unwrap();
    assert_eq!(removed.keys, vec!["pdfs/paper.pdf".to_string()]);
    assert_eq!(
        db.deleted_objects(scope).unwrap(),
        vec!["pdfs/paper.pdf".to_string()]
    );
    assert_eq!(
        db.get_document(&keeper.id)
            .unwrap()
            .unwrap()
            .remote_key
            .as_deref(),
        Some("pdfs/alias.pdf")
    );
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
fn renaming_before_the_first_upload_remembers_the_desired_key() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.file_name = "Before.pdf".to_string();
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();

    db.rename_document_and_queue("abc", "After", "After.pdf", Some("pdfs/After.pdf"))
        .unwrap();
    assert_eq!(
        db.pending_rename("abc").unwrap(),
        Some((String::new(), "pdfs/After.pdf".to_string())),
        "a first upload has no object yet, so the journal remembers only the wanted key"
    );
    assert!(
        db.pending_renames(scope).unwrap().is_empty(),
        "there is no object to move until the upload records one"
    );

    // A second rename before the upload commits replaces the target, not the source.
    db.rename_document_and_queue("abc", "Later", "Later.pdf", Some("pdfs/Later.pdf"))
        .unwrap();
    assert_eq!(
        db.pending_rename("abc").unwrap(),
        Some((String::new(), "pdfs/Later.pdf".to_string()))
    );

    // Nothing of ours is in the bucket yet, so removal must not tombstone the wanted name.
    let removed = db.remove_document_and_mark_deleted("abc").unwrap().unwrap();
    assert!(removed.keys.is_empty());
    assert!(db.deleted_objects(scope).unwrap().is_empty());
}

#[test]
fn recording_the_first_upload_binds_a_rename_that_landed_during_it() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.file_name = "Before.pdf".to_string();
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    db.rename_document_and_queue("abc", "After", "After.pdf", Some("pdfs/After.pdf"))
        .unwrap();

    assert!(
        db.record_upload("abc", scope, "pdfs/Before.pdf", "etag", 99)
            .unwrap()
    );

    let document = db.get_document("abc").unwrap().unwrap();
    assert_eq!(document.file_name, "After.pdf");
    assert_eq!(document.remote_key.as_deref(), Some("pdfs/Before.pdf"));
    assert_eq!(
        db.pending_rename("abc").unwrap(),
        Some(("pdfs/Before.pdf".to_string(), "pdfs/After.pdf".to_string())),
        "the upload landed under the old name, so the next move starts from that key"
    );
    assert_eq!(
        db.pending_renames(scope).unwrap(),
        vec![(
            "abc".to_string(),
            "pdfs/Before.pdf".to_string(),
            "pdfs/After.pdf".to_string()
        )]
    );
}

#[test]
fn recording_an_upload_clears_a_pending_deletion_of_its_key() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.file_name = "b.pdf".to_string();
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    db.mark_object_deleted(scope, "pdfs/b.pdf").unwrap();
    db.mark_object_deleted(scope, "pdfs/other.pdf").unwrap();
    assert!(db.begin_upload("abc", scope, "pdfs/b.pdf").unwrap());

    assert!(
        db.record_upload("abc", scope, "pdfs/b.pdf", "etag", 1234)
            .unwrap()
    );

    assert_eq!(
        db.deleted_objects(scope).unwrap(),
        vec!["pdfs/other.pdf".to_string()],
        "the upload supersedes only the deletion of its own key"
    );
    let document = db.get_document("abc").unwrap().unwrap();
    assert_eq!(document.remote_key.as_deref(), Some("pdfs/b.pdf"));
    assert!(db.sync_record(scope, "pdfs/b.pdf").unwrap().is_some());
}

#[test]
fn finishing_a_rename_clears_a_pending_deletion_of_the_target() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.remote_key = Some("pdfs/a.pdf".to_string());
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    db.rename_document_and_queue("abc", "B", "B.pdf", Some("pdfs/B.pdf"))
        .unwrap();
    db.mark_object_deleted(scope, "pdfs/B.pdf").unwrap();
    db.mark_object_deleted(scope, "pdfs/other.pdf").unwrap();

    db.finish_rename("abc", scope, "pdfs/a.pdf", "pdfs/B.pdf", "etag", 1234)
        .unwrap();

    assert_eq!(
        db.deleted_objects(scope).unwrap(),
        vec!["pdfs/other.pdf".to_string()],
        "the moved object supersedes only the deletion of its target"
    );
    let document = db.get_document("abc").unwrap().unwrap();
    assert_eq!(document.remote_key.as_deref(), Some("pdfs/B.pdf"));
    assert!(db.pending_rename("abc").unwrap().is_none());
    assert!(db.sync_record(scope, "pdfs/B.pdf").unwrap().is_some());
}

#[test]
fn a_deletion_marker_is_dropped_once_a_live_document_owns_the_key() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let key = "pdfs/B.pdf";
    let mut doomed = sample_document("doomed");
    doomed.remote_key = Some(key.to_string());
    doomed.bucket = Some(scope.to_string());
    db.upsert_document(&doomed).unwrap();
    db.remove_document_and_mark_deleted(&doomed.id).unwrap();

    // An owner in another bucket says nothing about this bucket's key.
    let mut foreign = sample_document("foreign");
    foreign.remote_key = Some(key.to_string());
    foreign.bucket = Some("s3:other/books".to_string());
    db.upsert_document(&foreign).unwrap();

    // No live document owns the key in this bucket yet: keep deleting.
    assert!(!db.drop_superseded_deletion(scope, key).unwrap());
    assert_eq!(db.deleted_objects(scope).unwrap(), vec![key.to_string()]);

    // A later document takes the key over and records its object there.
    let mut replacement = sample_document("replacement");
    replacement.remote_key = Some(key.to_string());
    replacement.bucket = Some(scope.to_string());
    db.upsert_document(&replacement).unwrap();
    db.record_sync(
        scope,
        key,
        "etag",
        replacement.size_bytes,
        Path::new(&replacement.local_path),
    )
    .unwrap();

    assert!(db.drop_superseded_deletion(scope, key).unwrap());
    assert!(db.deleted_objects(scope).unwrap().is_empty());
    assert!(
        db.sync_record(scope, key).unwrap().is_some(),
        "settling a stale marker must keep the live document's sync record"
    );
    assert_eq!(
        db.get_document(&replacement.id)
            .unwrap()
            .unwrap()
            .remote_key
            .as_deref(),
        Some(key),
        "the live document must keep the key"
    );
}

#[test]
fn recording_an_upload_at_the_wanted_key_settles_the_intent() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.file_name = "Before.pdf".to_string();
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    db.rename_document_and_queue("abc", "After", "After.pdf", Some("pdfs/After.pdf"))
        .unwrap();

    assert!(
        db.record_upload("abc", scope, "pdfs/After.pdf", "etag", 99)
            .unwrap()
    );

    let document = db.get_document("abc").unwrap().unwrap();
    assert_eq!(document.remote_key.as_deref(), Some("pdfs/After.pdf"));
    assert!(
        db.pending_rename("abc").unwrap().is_none(),
        "an upload that already used the new name needs no follow-up move"
    );
}

#[test]
fn assigning_a_remote_key_binds_a_first_upload_rename() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.file_name = "Before.pdf".to_string();
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    db.rename_document_and_queue("abc", "After", "After.pdf", Some("pdfs/After.pdf"))
        .unwrap();

    // Re-importing the same bytes under their bucket key takes this path.
    db.set_remote_key("abc", Some("pdfs/Before.pdf"), Some(scope))
        .unwrap();
    assert_eq!(
        db.pending_rename("abc").unwrap(),
        Some(("pdfs/Before.pdf".to_string(), "pdfs/After.pdf".to_string())),
        "the key assigned outside record_upload must bind the intent too"
    );

    let mut other = sample_document("def");
    other.file_name = "Original.pdf".to_string();
    other.bucket = Some(scope.to_string());
    db.upsert_document(&other).unwrap();
    db.rename_document_and_queue("def", "Wanted", "Wanted.pdf", Some("pdfs/Wanted.pdf"))
        .unwrap();
    let mut downloaded = other.clone();
    downloaded.remote_key = Some("pdfs/Original.pdf".to_string());
    db.register_remote_document(&downloaded, scope, "pdfs/Original.pdf")
        .unwrap()
        .unwrap();
    assert_eq!(
        db.pending_rename("def").unwrap(),
        Some((
            "pdfs/Original.pdf".to_string(),
            "pdfs/Wanted.pdf".to_string()
        )),
        "registration from a download must bind the intent to the downloaded key"
    );
}

#[test]
fn renaming_back_before_the_first_upload_lands_on_the_original_name() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.title = "Before".to_string();
    document.file_name = "Before.pdf".to_string();
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();

    db.rename_document_and_queue("abc", "After", "After.pdf", Some("pdfs/After.pdf"))
        .unwrap();
    db.rename_document_and_queue("abc", "Before", "Before.pdf", Some("pdfs/Before.pdf"))
        .unwrap();
    assert!(
        db.record_upload("abc", scope, "pdfs/Before.pdf", "etag", 99)
            .unwrap()
    );

    assert!(
        db.pending_rename("abc").unwrap().is_none(),
        "an upload under the restored name already matches the intent"
    );
    assert_eq!(
        db.get_document("abc")
            .unwrap()
            .unwrap()
            .remote_key
            .as_deref(),
        Some("pdfs/Before.pdf")
    );
}

#[test]
fn abandoning_a_missing_rename_releases_the_document_and_its_sync_record() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.remote_key = Some("pdfs/a.pdf".to_string());
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    db.record_sync(scope, "pdfs/a.pdf", "etag", 10, Path::new("/tmp/abc.pdf"))
        .unwrap();
    db.rename_document_and_queue("abc", "B", "B.pdf", Some("pdfs/B.pdf"))
        .unwrap();

    db.abandon_missing_rename("abc", scope, "pdfs/a.pdf", "pdfs/B.pdf")
        .unwrap();

    let after = db.get_document("abc").unwrap().unwrap();
    assert!(
        after.remote_key.is_none(),
        "the stale bucket key is released"
    );
    assert_eq!(after.file_name, "B.pdf", "the local rename is kept");
    assert!(db.pending_rename("abc").unwrap().is_none());
    assert!(db.sync_record(scope, "pdfs/a.pdf").unwrap().is_none());
}

#[test]
fn abandoning_a_missing_rename_leaves_a_newer_journal_entry_alone() {
    let db = Db::open_in_memory().unwrap();
    let scope = "s3:test/books";
    let mut document = sample_document("abc");
    document.remote_key = Some("pdfs/a.pdf".to_string());
    document.bucket = Some(scope.to_string());
    db.upsert_document(&document).unwrap();
    // The user renamed again while the first retry was reading the bucket.
    db.rename_document_and_queue("abc", "B", "B.pdf", Some("pdfs/B.pdf"))
        .unwrap();
    db.rename_document_and_queue("abc", "C", "C.pdf", Some("pdfs/C.pdf"))
        .unwrap();

    db.abandon_missing_rename("abc", scope, "pdfs/a.pdf", "pdfs/B.pdf")
        .unwrap();

    assert_eq!(
        db.pending_rename("abc").unwrap(),
        Some(("pdfs/a.pdf".to_string(), "pdfs/C.pdf".to_string())),
        "an older retry must not drop the newer queued move"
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

#[test]
fn highlights_toggle_recolor_and_cascade() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();

    assert!(db.highlights("abc").unwrap().is_empty());

    // A new highlight is stored with its range, color, and passage.
    let change = db
        .toggle_highlight(
            "abc",
            2,
            30,
            10,
            HighlightColor::Yellow,
            AnnotationStyle::Highlight,
            passage("a passage"),
        )
        .unwrap();
    let HighlightChange::Added(added) = change else {
        panic!("expected the first toggle to add a highlight");
    };
    assert_eq!((added.start, added.end), (10, 30), "ends are ordered");
    assert_eq!(db.highlights("abc").unwrap(), vec![added.clone()]);

    // Toggling the same color over a range it already covers removes it.
    let change = db
        .toggle_highlight(
            "abc",
            2,
            12,
            14,
            HighlightColor::Yellow,
            AnnotationStyle::Highlight,
            passage("a passage"),
        )
        .unwrap();
    assert_eq!(change, HighlightChange::Removed(1));
    assert!(db.highlights("abc").unwrap().is_empty());

    // A different color recolors only the selection. The glyphs it does not
    // cover stay in the old color.
    db.toggle_highlight(
        "abc",
        2,
        10,
        20,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        passage("first"),
    )
    .unwrap();
    let change = db
        .toggle_highlight(
            "abc",
            2,
            15,
            25,
            HighlightColor::Blue,
            AnnotationStyle::Highlight,
            labeled,
        )
        .unwrap();
    let HighlightChange::Added(blue) = change else {
        panic!("expected a recolor to add a highlight");
    };
    assert_eq!(blue.color, HighlightColor::Blue);
    assert_eq!((blue.start, blue.end), (15, 25));
    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].color, HighlightColor::Yellow);
    assert_eq!((stored[0].start, stored[0].end), (10, 14));
    assert_eq!(stored[0].text, "10-14");
    assert_eq!(stored[1].color, HighlightColor::Blue);
    assert_eq!((stored[1].start, stored[1].end), (15, 25));

    // Highlights on another page do not overlap.
    db.toggle_highlight(
        "abc",
        3,
        15,
        25,
        HighlightColor::Green,
        AnnotationStyle::Highlight,
        passage("other page"),
    )
    .unwrap();
    assert_eq!(db.highlights("abc").unwrap().len(), 3);

    // Removing a document removes its highlights.
    db.remove_document_and_mark_deleted("abc").unwrap();
    assert!(db.highlights("abc").unwrap().is_empty());
}

#[test]
fn a_highlight_with_an_unknown_color_still_reads() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_highlight(
        "abc",
        0,
        1,
        2,
        HighlightColor::Purple,
        AnnotationStyle::Highlight,
        passage("x"),
    )
    .unwrap();
    db.lock()
        .execute("UPDATE highlights SET color = 'chartreuse'", [])
        .unwrap();

    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].color, HighlightColor::Yellow);
}

#[test]
fn a_v9_database_gains_the_style_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");

    // Build a database at v9: the highlights table without `style`, holding
    // one annotation written by the older schema.
    {
        let db = Db::open(&path).unwrap();
        db.upsert_document(&sample_document("abc")).unwrap();
        db.lock()
            .execute_batch(
                "ALTER TABLE highlights DROP COLUMN style;
                 INSERT INTO highlights
                     (document_id, page, start_glyph, end_glyph, color, text, created_at)
                 VALUES ('abc', 0, 1, 2, 'yellow', 'x', 0);
                 PRAGMA user_version = 9;",
            )
            .unwrap();
    }

    // Reopening migrates it to v10; the old row reads as a filled highlight.
    let db = Db::open(&path).unwrap();
    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].style, AnnotationStyle::Highlight);
}

#[test]
fn underline_and_highlight_are_separate_annotations() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();

    db.toggle_highlight(
        "abc",
        0,
        10,
        20,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        labeled,
    )
    .unwrap();
    let change = db
        .toggle_highlight(
            "abc",
            0,
            10,
            20,
            HighlightColor::Yellow,
            AnnotationStyle::Underline,
            labeled,
        )
        .unwrap();
    let HighlightChange::Added(added) = change else {
        panic!("expected the underline to be added");
    };
    assert_eq!(added.style, AnnotationStyle::Underline);

    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 2);
    assert!(
        stored
            .iter()
            .any(|annotation| annotation.style == AnnotationStyle::Highlight)
    );
    assert!(
        stored
            .iter()
            .any(|annotation| annotation.style == AnnotationStyle::Underline)
    );

    // Removing the underline leaves the highlight in place.
    let change = db
        .toggle_highlight(
            "abc",
            0,
            10,
            20,
            HighlightColor::Yellow,
            AnnotationStyle::Underline,
            labeled,
        )
        .unwrap();
    assert_eq!(change, HighlightChange::Removed(1));
    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].style, AnnotationStyle::Highlight);
}

#[test]
fn an_annotation_with_an_unknown_style_still_reads() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_highlight(
        "abc",
        0,
        1,
        2,
        HighlightColor::Purple,
        AnnotationStyle::Underline,
        passage("x"),
    )
    .unwrap();
    db.lock()
        .execute("UPDATE highlights SET style = 'strike'", [])
        .unwrap();

    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].style, AnnotationStyle::Highlight);
}

#[test]
fn underlining_a_highlight_leaves_it_intact() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_highlight(
        "abc",
        0,
        10,
        40,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        labeled,
    )
    .unwrap();

    // A different style is not consumed: the highlight stays whole.
    db.toggle_highlight(
        "abc",
        0,
        15,
        25,
        HighlightColor::Yellow,
        AnnotationStyle::Underline,
        labeled,
    )
    .unwrap();
    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 2);
    assert!(stored.iter().any(|annotation| {
        annotation.style == AnnotationStyle::Highlight
            && (annotation.start, annotation.end) == (10, 40)
    }));
    assert!(stored.iter().any(|annotation| {
        annotation.style == AnnotationStyle::Underline
            && (annotation.start, annotation.end) == (15, 25)
    }));

    // Removing the underline leaves the highlight untouched.
    db.toggle_highlight(
        "abc",
        0,
        15,
        25,
        HighlightColor::Yellow,
        AnnotationStyle::Underline,
        labeled,
    )
    .unwrap();
    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!((stored[0].start, stored[0].end), (10, 40));
}

#[test]
fn replacing_highlights_restores_a_snapshot() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_highlight(
        "abc",
        0,
        10,
        20,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        labeled,
    )
    .unwrap();
    let snapshot = db.highlights("abc").unwrap();

    db.toggle_highlight(
        "abc",
        0,
        30,
        40,
        HighlightColor::Blue,
        AnnotationStyle::Underline,
        labeled,
    )
    .unwrap();
    assert_eq!(db.highlights("abc").unwrap().len(), 2);

    // Restoring brings back exactly the snapshot, ids included.
    db.replace_highlights("abc", &snapshot).unwrap();
    assert_eq!(db.highlights("abc").unwrap(), snapshot);

    // A snapshot from another document is refused, leaving the rows alone.
    let mut foreign = snapshot.clone();
    foreign[0].document_id = "other".to_string();
    assert!(db.replace_highlights("abc", &foreign).is_err());
    assert_eq!(db.highlights("abc").unwrap(), snapshot);

    // An empty snapshot clears the document's annotations.
    db.replace_highlights("abc", &[]).unwrap();
    assert!(db.highlights("abc").unwrap().is_empty());
}

#[test]
fn a_failed_replace_leaves_the_annotations_alone() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_highlight(
        "abc",
        0,
        10,
        20,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        labeled,
    )
    .unwrap();
    let snapshot = db.highlights("abc").unwrap();

    // The duplicate id breaks the primary key, so the transaction rolls
    // back instead of leaving the document half-restored.
    let mut broken = snapshot.clone();
    broken.push(snapshot[0].clone());
    assert!(db.replace_highlights("abc", &broken).is_err());
    assert_eq!(db.highlights("abc").unwrap(), snapshot);
}

#[test]
fn a_failed_bookmark_replace_leaves_the_bookmarks_alone() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_bookmark("abc", 3).unwrap();
    let snapshot = db.bookmarks("abc").unwrap();

    // The duplicate page breaks the primary key and rolls the restore back.
    let mut broken = snapshot.clone();
    broken.push(snapshot[0].clone());
    assert!(db.replace_bookmarks("abc", &broken).is_err());
    assert_eq!(db.bookmarks("abc").unwrap(), snapshot);
}

#[test]
fn replacing_bookmarks_restores_a_snapshot() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_bookmark("abc", 3).unwrap();
    let snapshot = db.bookmarks("abc").unwrap();

    db.toggle_bookmark("abc", 7).unwrap();
    assert_eq!(db.bookmarks("abc").unwrap().len(), 2);

    db.replace_bookmarks("abc", &snapshot).unwrap();
    assert_eq!(db.bookmarks("abc").unwrap(), snapshot);

    // A snapshot from another document is refused.
    let mut foreign = snapshot.clone();
    foreign[0].document_id = "other".to_string();
    assert!(db.replace_bookmarks("abc", &foreign).is_err());

    db.replace_bookmarks("abc", &[]).unwrap();
    assert!(db.bookmarks("abc").unwrap().is_empty());
}

#[test]
fn a_wider_selection_extends_an_existing_highlight() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_highlight(
        "abc",
        0,
        10,
        20,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        passage("core"),
    )
    .unwrap();

    // Selecting only part of the highlight and picking its color removes it.
    db.toggle_highlight(
        "abc",
        0,
        12,
        18,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        passage("part"),
    )
    .unwrap();
    assert!(db.highlights("abc").unwrap().is_empty());

    // Selecting a wider range and picking the same color extends it.
    db.toggle_highlight(
        "abc",
        0,
        10,
        20,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        passage("core"),
    )
    .unwrap();
    db.toggle_highlight(
        "abc",
        0,
        5,
        25,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        passage("wider"),
    )
    .unwrap();
    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!((stored[0].start, stored[0].end), (5, 25));
    assert_eq!(stored[0].text, "wider");

    // Overlapping one end and picking the same color keeps the other end.
    db.toggle_highlight(
        "abc",
        0,
        20,
        40,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        labeled,
    )
    .unwrap();
    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!((stored[0].start, stored[0].end), (5, 40));
    assert_eq!(stored[0].text, "5-40");
}

#[test]
fn recoloring_the_middle_keeps_both_sides() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.toggle_highlight(
        "abc",
        0,
        10,
        40,
        HighlightColor::Yellow,
        AnnotationStyle::Highlight,
        labeled,
    )
    .unwrap();

    db.toggle_highlight(
        "abc",
        0,
        15,
        25,
        HighlightColor::Blue,
        AnnotationStyle::Highlight,
        labeled,
    )
    .unwrap();
    let stored = db.highlights("abc").unwrap();
    assert_eq!(stored.len(), 3);
    assert_eq!(
        (
            stored[0].color,
            stored[0].start,
            stored[0].end,
            stored[0].text.as_str()
        ),
        (HighlightColor::Yellow, 10, 14, "10-14")
    );
    assert_eq!(
        (
            stored[1].color,
            stored[1].start,
            stored[1].end,
            stored[1].text.as_str()
        ),
        (HighlightColor::Blue, 15, 25, "15-25")
    );
    assert_eq!(
        (
            stored[2].color,
            stored[2].start,
            stored[2].end,
            stored[2].text.as_str()
        ),
        (HighlightColor::Yellow, 26, 40, "26-40")
    );
}

/// Passage text that names the range, so a trimmed piece is distinguishable
/// from the selection that produced it.
fn labeled(start: usize, end: usize) -> String {
    format!("{start}-{end}")
}

#[test]
fn renaming_a_category_moves_or_merges_its_documents() {
    let db = Db::open_in_memory().unwrap();
    db.upsert_document(&sample_document("abc")).unwrap();
    db.upsert_document(&sample_document("def")).unwrap();
    db.replace_document_categories("abc", &["Physics".into(), "Science".into()])
        .unwrap();
    db.replace_document_categories("def", &["physics".into()])
        .unwrap();
    let hue = |name: &str| {
        db.category_colors()
            .unwrap()
            .into_iter()
            .find(|(category, _)| category.eq_ignore_ascii_case(name))
            .map(|(_, hue)| hue)
            .unwrap()
    };
    let physics_hue = hue("Physics");

    // A new name moves every document that had the old one, keeping its color.
    db.rename_category("Physics", "Astronomy").unwrap();
    assert_eq!(
        db.document_categories("abc").unwrap(),
        vec!["Astronomy".to_string(), "Science".to_string()]
    );
    assert_eq!(
        db.document_categories("def").unwrap(),
        vec!["Astronomy".to_string()]
    );
    assert_eq!(hue("Astronomy"), physics_hue);

    // Renaming onto an existing category merges them without duplicates,
    // keeping the existing category's color.
    let science_hue = hue("Science");
    db.rename_category("Astronomy", "Science").unwrap();
    assert_eq!(
        db.document_categories("abc").unwrap(),
        vec!["Science".to_string()]
    );
    assert_eq!(
        db.document_categories("def").unwrap(),
        vec!["Science".to_string()]
    );
    assert_eq!(hue("Science"), science_hue);

    // Changing only the spelling keeps the documents and the color.
    db.rename_category("Science", "science").unwrap();
    assert_eq!(
        db.document_categories("abc").unwrap(),
        vec!["science".to_string()]
    );
    assert_eq!(hue("science"), science_hue);
}

#[test]
fn categories_attach_to_documents_and_cascade() {
    let db = Db::open_in_memory().unwrap();
    let mut first = sample_document("abc");
    first.title = "A".to_string();
    let mut second = sample_document("def");
    second.title = "B".to_string();
    db.upsert_document(&first).unwrap();
    db.upsert_document(&second).unwrap();

    assert!(db.list_categories().unwrap().is_empty());
    db.replace_document_categories("abc", &["Physics".into(), "Research".into()])
        .unwrap();
    // Another spelling of the same name is the same category.
    db.replace_document_categories("def", &["physics".into()])
        .unwrap();
    assert_eq!(
        db.list_categories().unwrap(),
        vec!["Physics".to_string(), "Research".to_string()]
    );
    assert_eq!(
        db.document_categories("abc").unwrap(),
        vec!["Physics".to_string(), "Research".to_string()]
    );

    // The library list carries each document's categories.
    let entries = db.list_library(None).unwrap();
    let entry = |id: &str| {
        entries
            .iter()
            .find(|entry| entry.document.id == id)
            .unwrap()
    };
    let names = |id: &str| -> Vec<String> { entry(id).categories.clone() };
    assert_eq!(
        names("abc"),
        vec!["Physics".to_string(), "Research".to_string()]
    );
    assert_eq!(names("def"), vec!["physics".to_string()]);

    // Replacing drops the old set.
    db.replace_document_categories("abc", &["Books".into()])
        .unwrap();
    assert_eq!(
        db.document_categories("abc").unwrap(),
        vec!["Books".to_string()]
    );

    // Deleting a category removes it from every document.
    db.delete_category("PHYSICS").unwrap();
    assert!(db.document_categories("def").unwrap().is_empty());
    assert_eq!(db.list_categories().unwrap(), vec!["Books".to_string()]);

    // Removing a document removes its categories.
    db.remove_document_and_mark_deleted("abc").unwrap();
    assert!(db.list_categories().unwrap().is_empty());
}

#[test]
fn finishing_a_rename_transfers_remote_key_ownership() {
    let db = Db::open_in_memory().unwrap();
    let scope = "mount:/books";
    let mut current_owner = sample_document("current-owner");
    current_owner.remote_key = Some("target.pdf".to_string());
    current_owner.bucket = Some(scope.to_string());
    db.upsert_document(&current_owner).unwrap();

    let mut renamed = sample_document("renamed");
    renamed.remote_key = Some("source.pdf".to_string());
    renamed.bucket = Some(scope.to_string());
    db.upsert_document(&renamed).unwrap();

    db.finish_rename(
        &renamed.id,
        scope,
        "source.pdf",
        "target.pdf",
        "renamed-etag",
        renamed.size_bytes,
    )
    .unwrap();

    assert_eq!(
        db.get_document(&current_owner.id)
            .unwrap()
            .unwrap()
            .remote_key,
        None
    );
    assert_eq!(
        db.get_document(&renamed.id)
            .unwrap()
            .unwrap()
            .remote_key
            .as_deref(),
        Some("target.pdf")
    );
}

#[test]
fn recording_an_upload_transfers_remote_key_ownership() {
    let db = Db::open_in_memory().unwrap();
    let scope = "mount:/books";
    let mut owner = sample_document("owner");
    owner.remote_key = Some("a.pdf".to_string());
    owner.bucket = Some(scope.to_string());
    db.upsert_document(&owner).unwrap();

    let mut replacement = sample_document("replacement");
    replacement.bucket = Some(scope.to_string());
    db.upsert_document(&replacement).unwrap();

    db.record_upload(
        &replacement.id,
        scope,
        "a.pdf",
        "replacement-etag",
        replacement.size_bytes,
    )
    .unwrap();

    assert_eq!(
        db.get_document(&owner.id).unwrap().unwrap().remote_key,
        None
    );
    assert_eq!(
        db.get_document(&replacement.id)
            .unwrap()
            .unwrap()
            .remote_key
            .as_deref(),
        Some("a.pdf")
    );
}

#[test]
fn migration_keeps_the_latest_document_bound_to_a_duplicated_bucket_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let db = Db::open(&path).unwrap();
    let scope = "mount:/books";
    let mut original = sample_document("original");
    original.remote_key = Some("a.pdf".to_string());
    original.bucket = Some(scope.to_string());
    db.upsert_document(&original).unwrap();

    // Simulate a version-10 database written before the unique-key migration,
    // with a later registration for replacement bytes bound to the same key.
    {
        let conn = db.lock();
        conn.execute_batch(
            "DROP INDEX documents_bucket_remote_key;
             PRAGMA user_version = 10;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO documents
                (id, title, file_name, local_path, size_bytes, page_count, remote_key,
                 created_at, updated_at, last_opened_at, bucket)
             SELECT 'replacement', title, file_name, '/tmp/replacement.pdf', size_bytes,
                    page_count, remote_key, created_at, updated_at, last_opened_at, bucket
             FROM documents WHERE id = 'original'",
            [],
        )
        .unwrap();
    }
    db.record_sync(
        scope,
        "a.pdf",
        "replacement-etag",
        original.size_bytes,
        Path::new("/tmp/replacement.pdf"),
    )
    .unwrap();
    drop(db);

    let migrated = Db::open(&path).unwrap();

    assert_eq!(
        migrated
            .get_document("original")
            .unwrap()
            .unwrap()
            .remote_key,
        None,
        "the older document must not retain the replacement's key"
    );
    assert_eq!(
        migrated
            .get_document("replacement")
            .unwrap()
            .unwrap()
            .remote_key
            .as_deref(),
        Some("a.pdf"),
        "the document registered from the current bucket bytes must keep the key"
    );
    assert!(
        migrated
            .lock()
            .execute(
                "UPDATE documents SET remote_key = 'a.pdf' WHERE id = 'original'",
                [],
            )
            .is_err(),
        "the migration must enforce one live owner per bucket key"
    );
}

fn passage(text: &str) -> impl Fn(usize, usize) -> String + '_ {
    move |_, _| text.to_string()
}

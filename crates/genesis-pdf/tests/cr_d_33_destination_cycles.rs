//! Regression tests for CR-D-33: self-referential destinations used to make
//! `resolve_destination` recurse until the thread opening the document
//! overflowed its stack.

use genesis_pdf::pdf::{PdfRenderer, RenderOutcome};
use genesis_pdf::toc::TocEntry;

/// Assemble a PDF with a correct cross-reference table from raw objects.
fn build_pdf(objects: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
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

/// A two-page PDF whose catalog carries `catalog_extra` and whose outline has
/// two entries: `Looping`, which uses `dest`, and a following entry that
/// points at the second page. `extra_objects` are appended starting at object
/// 8.
fn pdf_with_outline(catalog_extra: &str, dest: &str, extra_objects: &[&str]) -> Vec<u8> {
    let mut objects = vec![
        format!("<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R {catalog_extra} >>"),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
        "<< /Type /Outlines /First 6 0 R /Last 7 0 R /Count 2 >>".to_string(),
        format!("<< /Title (Looping) /Parent 5 0 R /Next 7 0 R {dest} >>"),
        "<< /Title (Following) /Parent 5 0 R /Dest [4 0 R /Fit] >>".to_string(),
    ];
    objects.extend(extra_objects.iter().map(|object| (*object).to_string()));
    build_pdf(&objects)
}

/// Open `pdf` through the real rendering worker, the path that crashed for
/// CR-D-33, and return the extracted outline once the document finishes
/// loading.
fn load_toc(pdf: Vec<u8>) -> Vec<TocEntry> {
    let dir = tempfile::tempdir().expect("should create a temporary directory");
    let path = dir.path().join("document.pdf");
    std::fs::write(&path, pdf).expect("should write the test PDF");

    let (renderer, mut events) = PdfRenderer::start();
    renderer.open("document", path, 1);

    let outcome = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("should build a tokio runtime")
        .block_on(events.next())
        .expect("the worker should report a load outcome");
    match outcome {
        RenderOutcome::Loaded {
            page_count, toc, ..
        } => {
            assert_eq!(page_count, 2);
            toc
        }
        RenderOutcome::Failed { message, .. } => panic!("document failed to load: {message}"),
        _ => panic!("expected a load outcome"),
    }
}

/// Assert the looping entry came back without a page target while the rest of
/// the outline still resolved normally.
fn assert_looping_entry_unresolved(toc: &[TocEntry]) {
    assert_eq!(toc.len(), 2, "{toc:?}");
    assert_eq!(toc[0].title, "Looping");
    assert_eq!(toc[0].page, None);
    assert_eq!(toc[1].title, "Following");
    assert_eq!(toc[1].page, Some(1));
}

#[test]
fn self_referential_catalog_name_is_unresolved() {
    let pdf = pdf_with_outline("/Dests << /Loop /Loop >>", "/Dest /Loop", &[]);
    assert_looping_entry_unresolved(&load_toc(pdf));
}

#[test]
fn self_referential_name_tree_entry_is_unresolved() {
    let pdf = pdf_with_outline(
        "/Names << /Dests 8 0 R >>",
        "/Dest (Loop)",
        &["<< /Names [(Loop) (Loop)] >>"],
    );
    assert_looping_entry_unresolved(&load_toc(pdf));
}

#[test]
fn destination_dict_leading_back_to_its_name_is_unresolved() {
    let pdf = pdf_with_outline(
        "/Dests << /Loop 8 0 R >>",
        "/Dest /Loop",
        &["<< /D /Loop >>"],
    );
    assert_looping_entry_unresolved(&load_toc(pdf));
}

#[test]
fn self_referential_goto_action_is_unresolved() {
    let pdf = pdf_with_outline(
        "/Dests << /Loop /Loop >>",
        "/A << /S /GoTo /D /Loop >>",
        &[],
    );
    assert_looping_entry_unresolved(&load_toc(pdf));
}

#[test]
fn multi_hop_mixed_cycle_is_unresolved() {
    let pdf = pdf_with_outline(
        "/Dests << /A 8 0 R >> /Names << /Dests 9 0 R >>",
        "/Dest /A",
        &["<< /D (B) >>", "<< /Names [(B) /A] >>"],
    );
    assert_looping_entry_unresolved(&load_toc(pdf));
}

#[test]
fn legitimate_destination_chain_still_resolves() {
    let pdf = pdf_with_outline(
        "/Dests << /Alias /Final /Final [4 0 R /Fit] >>",
        "/Dest /Alias",
        &[],
    );
    let toc = load_toc(pdf);
    assert_eq!(toc.len(), 2);
    assert_eq!(toc[0].title, "Looping");
    assert_eq!(toc[0].page, Some(1));
    assert_eq!(toc[1].title, "Following");
    assert_eq!(toc[1].page, Some(1));
}

#[test]
fn overlong_destination_chain_is_unresolved() {
    let mut destinations = String::from("<< ");
    for step in 0..40 {
        destinations.push_str(&format!("/N{step} /N{} ", step + 1));
    }
    destinations.push_str("/N40 [3 0 R /Fit] >>");
    let pdf = pdf_with_outline(&format!("/Dests {destinations}"), "/Dest /N0", &[]);
    assert_looping_entry_unresolved(&load_toc(pdf));
}

#[test]
fn looping_outline_siblings_stop_without_a_stack_overflow() {
    let pdf = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
        "<< /Type /Outlines /First 6 0 R /Last 7 0 R /Count 2 >>".to_string(),
        "<< /Title (One) /Parent 5 0 R /Next 7 0 R /Dest [3 0 R /Fit] >>".to_string(),
        "<< /Title (Two) /Parent 5 0 R /Next 6 0 R /Dest [4 0 R /Fit] >>".to_string(),
    ]);
    let toc = load_toc(pdf);
    assert_eq!(toc.len(), 2);
    assert_eq!(toc[0].title, "One");
    assert_eq!(toc[0].page, Some(0));
    assert_eq!(toc[1].title, "Two");
    assert_eq!(toc[1].page, Some(1));
}

//! Regression tests for CR-D-17: a PDF memory-mapped from a mounted bucket
//! raises SIGBUS when the mount client truncates or rewrites the file in
//! place.
//!
//! The reader opens documents through `PdfRenderer`; mounted bucket objects
//! are registered in place at `<mount>/<key>`, so the worker must keep a
//! private copy of their bytes instead of a mapping. Only the library's own
//! content-addressed copies (`<library_dir>/<doc_id>.pdf`) are memory-mapped.
//!
//! `PdfRenderer::start_for_library` is the constructor the app uses. If the
//! worker ever maps a mount file again, rendering after the truncation raises
//! SIGBUS (signal 10) and the test binary dies, failing the suite.

// `clippy.toml`'s allow-unwrap-in-tests only applies inside the library's own
// `#[cfg(test)]` modules, not to a separate integration-test crate.
#![allow(clippy::unwrap_used)]

use std::{
    future::Future,
    path::Path,
    pin::pin,
    sync::{Arc, Condvar, Mutex},
    task::{Context, Poll, Wake, Waker},
};

use genesis_pdf::pdf::{PageTone, PdfEvents, PdfRenderer, RenderOutcome};

const PAGES: usize = 3;

/// Minimal std-only executor for the single async method `PdfEvents::next`
/// (integration tests do not get the library's tokio dependency).
fn block_on<F: Future>(future: F) -> F::Output {
    struct Signal {
        ready: Mutex<bool>,
        condvar: Condvar,
    }
    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            *self.ready.lock().unwrap() = true;
            self.condvar.notify_all();
        }
    }
    let signal = Arc::new(Signal {
        ready: Mutex::new(false),
        condvar: Condvar::new(),
    });
    let waker = Waker::from(Arc::clone(&signal));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        let mut ready = signal.ready.lock().unwrap();
        while !*ready {
            ready = signal.condvar.wait(ready).unwrap();
        }
        *ready = false;
    }
}

/// A valid multi-page PDF whose content streams carry real drawing operators,
/// so rendering a page reads bytes from the document.
fn build_pdf(pages: usize) -> Vec<u8> {
    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            (0..pages)
                .map(|index| format!("{} 0 R", index + 3))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    ];
    for index in 0..pages {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents {} 0 R >>",
            3 + pages + index
        ));
    }
    let mut content = String::new();
    for step in 0..200 {
        let x = (step % 200) as f32;
        content.push_str(&format!("{x} 10 m {x} 290 l S\n"));
    }
    for _ in 0..pages {
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        ));
    }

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
    out
}

fn expect_loaded(events: &mut PdfEvents) -> u32 {
    match block_on(events.next()) {
        Some(RenderOutcome::Loaded { page_count, .. }) => page_count,
        Some(RenderOutcome::Failed { message, .. }) => {
            panic!("the document did not load: {message}")
        }
        Some(_) => panic!("unexpected outcome before the load finished"),
        None => panic!("worker ended without reporting the load"),
    }
}

/// Truncate `path` in place from a separate process — what a mount client
/// refreshing or evicting the object does to the same inode.
fn truncate_in_place(path: &Path) {
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(r#": > "$1""#)
        .arg("sh")
        .arg(path)
        .status()
        .expect("could not run the truncating process");
    assert!(status.success(), "the truncating process failed");
    assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
}

#[test]
fn truncating_a_mounted_pdf_while_open_does_not_raise_sigbus() {
    let dir = tempfile::tempdir().unwrap();
    let library_dir = dir.path().join("library");
    let mount_dir = dir.path().join("mount");
    std::fs::create_dir_all(&library_dir).unwrap();
    std::fs::create_dir_all(&mount_dir).unwrap();
    let path = mount_dir.join("mounted-book.pdf");
    std::fs::write(&path, build_pdf(PAGES)).unwrap();

    // The worker the app runs: only `<library_dir>/<doc_id>.pdf` may be mapped.
    let (renderer, mut events) = PdfRenderer::start_for_library(library_dir);

    renderer.open("mounted-book", path.clone(), 1);
    assert_eq!(expect_loaded(&mut events), PAGES as u32);

    truncate_in_place(&path);

    // The worker answers from its private copy (or reports a clean failure)
    // instead of dying with SIGBUS on a stale mapping.
    renderer.render("mounted-book", 1, 0, 400, 0, PageTone::Natural);
    match block_on(events.next()) {
        Some(RenderOutcome::Rendered { .. }) | Some(RenderOutcome::Failed { .. }) => {}
        Some(_) => panic!("unexpected render outcome after the mount changed the file"),
        None => panic!("worker ended without answering the render"),
    }
}

#[test]
fn the_default_renderer_never_maps_an_arbitrary_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mounted-book.pdf");
    std::fs::write(&path, build_pdf(PAGES)).unwrap();

    // Without a library directory no file is known to be immutable, so the
    // renderer keeps a private copy.
    let (renderer, mut events) = PdfRenderer::start();
    renderer.open("mounted-book", path.clone(), 1);
    assert_eq!(expect_loaded(&mut events), PAGES as u32);

    truncate_in_place(&path);

    renderer.render("mounted-book", 1, 0, 400, 0, PageTone::Natural);
    match block_on(events.next()) {
        Some(RenderOutcome::Rendered { .. }) | Some(RenderOutcome::Failed { .. }) => {}
        Some(_) => panic!("unexpected render outcome after the mount changed the file"),
        None => panic!("worker ended without answering the render"),
    }
}

#[test]
fn library_copies_are_still_opened_and_rendered() {
    let dir = tempfile::tempdir().unwrap();
    let library_dir = dir.path().join("library");
    std::fs::create_dir_all(&library_dir).unwrap();
    // The library names its immutable copy `<doc_id>.pdf`.
    let path = library_dir.join("book1.pdf");
    std::fs::write(&path, build_pdf(PAGES)).unwrap();

    let (renderer, mut events) = PdfRenderer::start_for_library(library_dir);
    renderer.open("book1", path, 1);
    assert_eq!(expect_loaded(&mut events), PAGES as u32);

    renderer.render("book1", 1, 0, 400, 0, PageTone::Natural);
    match block_on(events.next()) {
        Some(RenderOutcome::Rendered { .. }) => {}
        Some(_) => panic!("a library copy should render"),
        None => panic!("worker ended without answering the render"),
    }
}

//! Regression test for CR-D-44: reopening a document whose file changed on
//! disk served the worker's stale cached parse.
//!
//! The reader opens documents through `PdfRenderer`. Mounted bucket objects
//! are registered in place at `<mount>/<key>` and refreshed by the mount
//! client, and a PDF can be repaired in place, so an `Open` for an id the
//! worker still holds must read the file again instead of replaying the
//! earlier parse.

// `clippy.toml`'s allow-unwrap-in-tests only applies inside the library's own
// `#[cfg(test)]` modules, not to a separate integration-test crate.
#![allow(clippy::unwrap_used)]

use std::{
    future::Future,
    pin::pin,
    sync::{Arc, Condvar, Mutex},
    task::{Context, Poll, Wake, Waker},
};

use genesis_pdf::pdf::{PageTone, PdfEvents, PdfRenderer, RenderOutcome};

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

/// A valid PDF with `page_count` empty pages.
fn build_pdf(page_count: usize) -> Vec<u8> {
    let kids: Vec<String> = (0..page_count)
        .map(|index| format!("{} 0 R", index + 3))
        .collect();
    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
            kids.join(" ")
        ),
    ];
    for _ in 0..page_count {
        objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string());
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

#[test]
fn reopening_a_changed_file_loads_the_new_parse() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mounted-object.pdf");
    std::fs::write(&path, build_pdf(1)).unwrap();

    let (renderer, mut events) = PdfRenderer::start();

    // 1. Open the document once: the worker parses and caches the 1-page file.
    renderer.open("doc-id", path.clone(), 1);
    assert_eq!(
        expect_loaded(&mut events),
        1,
        "baseline: the initial open parses the 1-page file"
    );

    // 2. The file at the same path changes on disk: the mount client refreshes
    //    the bucket object, or the PDF is repaired in place.
    std::fs::write(&path, build_pdf(3)).unwrap();

    // 3. Reopen the same document: the worker must read the 3-page file now
    //    at that path instead of replaying the cached 1-page parse.
    renderer.open("doc-id", path.clone(), 2);
    assert_eq!(
        expect_loaded(&mut events),
        3,
        "reopening must serve the 3-page file now at {}",
        path.display()
    );

    // 4. Renders must come from the new parse too: page 3 exists only in the
    //    replacement, so the stale parse would fail this render.
    renderer.render("doc-id", 2, 2, 200, 0, PageTone::Natural);
    match block_on(events.next()) {
        Some(RenderOutcome::Rendered {
            doc_id,
            generation,
            page,
            ..
        }) => {
            assert_eq!(doc_id, "doc-id");
            assert_eq!(generation, 2);
            assert_eq!(page, 2);
        }
        Some(RenderOutcome::Failed { message, .. }) => {
            panic!("the reopened document should render its third page: {message}")
        }
        Some(_) => panic!("unexpected outcome before the render finished"),
        None => panic!("worker ended without reporting the render"),
    }
}

//! Regression tests for CR-D-38: a panic while rendering a cover thumbnail
//! killed the thumbnail thread, so every cover requested afterwards was
//! silently dropped for the rest of the session.

use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

use genesis_pdf::thumbnails::{ThumbnailEvents, ThumbnailService};

const WAIT: Duration = Duration::from_secs(60);

/// Assemble a PDF with a correct cross-reference table from raw objects.
fn build_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn stream(content: &[u8]) -> Vec<u8> {
    let mut out = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    out.extend_from_slice(content);
    out.extend_from_slice(b"\nendstream");
    out
}

/// A plain one-page PDF whose first page renders fine as a cover.
fn good_pdf() -> Vec<u8> {
    build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents 4 0 R >>".to_vec(),
        stream(b"0 0 100 100 re f"),
    ])
}

/// A one-page PDF whose first page draws an image XObject with absurd
/// dimensions. Decoding its packed samples asks for a buffer larger than
/// `isize::MAX` bytes and panics with `capacity overflow` inside hayro.
fn panicking_pdf() -> Vec<u8> {
    let content = b"q 100 0 0 100 0 0 cm /Im1 Do Q";
    let mut image = b"<< /Type /XObject /Subtype /Image /Width 4000000000 /Height 4000000000 \
        /ColorSpace /DeviceGray /BitsPerComponent 1 /Length 1 >>\nstream\n"
        .to_vec();
    image.push(0);
    image.extend_from_slice(b"\nendstream");
    build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents 4 0 R \
          /Resources << /XObject << /Im1 5 0 R >> >> >>"
            .to_vec(),
        stream(content),
        image,
    ])
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("should write the test PDF");
    path
}

/// Bridge the async thumbnail stream into a blocking channel: yields each
/// finished cover's document id, then `<events ended>` when the stream ends.
fn pump_covers(mut events: ThumbnailEvents) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("should build a tokio runtime");
        runtime.block_on(async move {
            while let Some(thumbnail) = events.next().await {
                let _ = tx.send(thumbnail.document_id);
            }
            let _ = tx.send("<events ended>".to_string());
        });
    });
    rx
}

#[test]
fn a_render_panic_does_not_kill_the_thumbnail_thread() {
    let dir = tempfile::tempdir().unwrap();
    let good_1 = write(dir.path(), "good-1.pdf", &good_pdf());
    let bad = write(dir.path(), "bad.pdf", &panicking_pdf());
    let good_2 = write(dir.path(), "good-2.pdf", &good_pdf());

    let (service, events) = ThumbnailService::start();
    let covers = pump_covers(events);
    let cache = |name: &str| dir.path().join(format!("{name}.png"));

    // Baseline: the worker renders a normal cover.
    service.request("good-1", good_1, cache("good-1"));
    assert_eq!(
        covers.recv_timeout(WAIT).unwrap(),
        "good-1",
        "baseline cover did not arrive"
    );

    // The panicking document yields no cover, but the worker must log the
    // failure and keep serving the cover queued after it.
    service.request("bad", bad, cache("bad"));
    service.request("good-2", good_2, cache("good-2"));
    assert_eq!(
        covers.recv_timeout(WAIT).unwrap(),
        "good-2",
        "the thumbnail thread died on the renderer panic; later covers never arrive"
    );
}

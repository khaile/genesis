//! Print a PDF's table of contents.
//!
//! ```sh
//! cargo run -p genesis-pdf --example toc -- path/to/file.pdf
//! ```

fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .expect("usage: cargo run -p genesis-pdf --example toc -- <file.pdf>");
    let bytes = std::fs::read(path)?;
    let pdf = hayro::hayro_syntax::Pdf::new(bytes)?;
    let toc = genesis_pdf::toc::extract_toc(&pdf);
    if toc.is_empty() {
        println!("(no table of contents)");
    }
    for entry in toc {
        let page = entry
            .page
            .map(|page| format!("p{}", page + 1))
            .unwrap_or_else(|| "-".to_string());
        println!(
            "{}{}  {page}",
            "  ".repeat(entry.depth as usize),
            entry.title
        );
    }
    Ok(())
}

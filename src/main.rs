use std::path::PathBuf;

mod build_info;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    // Rune consumes its own flags; whatever is left is ours: an optional PDF.
    let initial_pdf = rune::extra_args()
        .iter()
        .find(|arg| arg.to_lowercase().ends_with(".pdf"))
        .map(PathBuf::from);

    genesis_ui::run(
        initial_pdf,
        genesis_ui::BuildInfo {
            version: build_info::VERSION,
            commit: build_info::COMMIT,
        },
    );
}

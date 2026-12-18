fn main() {
    if let Err(error) = genesis_bench::run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

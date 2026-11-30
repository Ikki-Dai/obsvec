use clap::Parser;

fn main() {
    let cli = obsvec::cli::Cli::parse();
    if let Err(err) = obsvec::cli::run(cli) {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

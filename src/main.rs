#[allow(dead_code)]
mod adapters;
mod cli;
mod project;
mod publish;

fn main() {
    if let Err(err) = cli::run() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

use std::process::ExitCode;

fn main() -> ExitCode {
    kb_baseline::cli::run(std::env::args_os())
}

use std::process::ExitCode;

fn main() -> ExitCode {
    kb_graph_cli::cli::run(std::env::args_os())
}

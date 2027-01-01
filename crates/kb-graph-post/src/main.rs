use std::process::ExitCode;

fn main() -> ExitCode {
    kb_graph_post::cli::run(std::env::args_os())
}

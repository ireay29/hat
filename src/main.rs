fn main() -> std::process::ExitCode {
    hat::cli::run(std::env::args_os().skip(1))
}

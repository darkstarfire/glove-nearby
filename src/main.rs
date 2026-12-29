use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let session = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => false,
        ["--session"] => true,
        ["--version"] => {
            println!("glove-nearby {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("usage: glove-nearby [--session]\n  --session: only stays if there is a paired computer, or if everyone may find this one");
            return ExitCode::from(2);
        }
    };
    match glove_nearby::service::run(session) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("glove-nearby: {e}");
            ExitCode::FAILURE
        }
    }
}

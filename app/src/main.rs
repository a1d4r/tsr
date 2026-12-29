mod access;
mod api;
mod file;
mod files;
mod library;
mod options;
mod playlist;
mod preload;
mod server;
mod socket;
#[cfg(test)]
mod stand;
mod status;
mod viewed;

use std::process::ExitCode;

use tokio::runtime::{Builder, LocalOptions};

use access::Accounts;
use options::{Command, Options, USAGE};

fn main() -> ExitCode {
    let options = match options::parse(std::env::args_os().skip(1)) {
        Ok(Command::Run(options)) => options,
        Ok(Command::Help) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("tsr {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("tsr: {error}\nTry 'tsr --help'.");
            return ExitCode::from(2);
        }
    };
    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tsr: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(options: &Options) -> Result<(), String> {
    let accounts = match options.auth.as_deref() {
        None => Accounts::default(),
        Some(account) => match account.strip_prefix('@') {
            None => Accounts::parse(account)?,
            Some(path) => std::fs::read_to_string(path)
                .map_err(|error| error.to_string())
                .and_then(|text| Accounts::parse(&text))
                .map_err(|error| format!("--auth: {path}: {error}"))?,
        },
    };
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build_local(LocalOptions::default())
        .map_err(|error| format!("cannot start: {error}"))?;
    let served = runtime.block_on(server::serve(options, accounts));
    // A name being looked up would hold up the end.
    runtime.shutdown_background();
    served
}

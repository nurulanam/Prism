//! The `rattlekit` command.

mod build;
mod cli;
mod dev;
mod info;
mod init;
mod templates;

use clap::Parser;

use cli::{Cli, Command};

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Init {
            path,
            name,
            force,
            ci,
        } => init::run(path, name, force, ci).map_err(dev::Error::from),
        Command::Dev { dev_url } => dev::run(dev_url),
        Command::Build => build::run(),
        Command::Doctor => info::run().map_err(dev::Error::from),
    };
    if let Err(error) = result {
        eprintln!("error: {}", error.message);
        std::process::exit(error.code);
    }
}

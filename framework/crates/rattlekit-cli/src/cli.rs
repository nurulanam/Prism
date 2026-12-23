//! Command-line argument definitions.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Build desktop apps with Rattle.
#[derive(Debug, Parser)]
#[command(name = "rattlekit", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a new RattleKit app.
    Init {
        /// Directory to create the app in.
        path: Option<PathBuf>,
        /// App name (defaults to the directory name).
        #[arg(long)]
        name: Option<String>,
        /// Write into a non-empty directory.
        #[arg(long)]
        force: bool,
        /// Non-interactive: take defaults.
        #[arg(long)]
        ci: bool,
    },
    /// Run the app in development mode.
    Dev {
        /// Frontend dev server URL; overrides `build.devUrl`.
        #[arg(long)]
        dev_url: Option<String>,
    },
    /// Build the app for release.
    Build,
    /// Check the development environment.
    Doctor,
}

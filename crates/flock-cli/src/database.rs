use anyhow::Result;
use clap::Subcommand;
use flock_store::database;
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum Action {
    /// Show the committed path, default, and any pending change.
    Status,
    /// Move flock.db into an existing absolute directory at the next cold start.
    Set { directory: PathBuf },
    /// Move back to the original directory. Existing files are never overwritten.
    Reset,
    /// Discard a pending move without touching either database.
    Cancel,
}

pub fn run(action: Action, json: bool) -> Result<()> {
    let home = flock_core::flock_home();
    match action {
        Action::Status => {}
        Action::Set { directory } => database::schedule(&home, Some(&directory))?,
        Action::Reset => database::schedule(&home, None)?,
        Action::Cancel => database::cancel(&home)?,
    }
    let status = database::status(&home)?;
    if json {
        println!("{}", serde_json::to_string(&status)?);
        return Ok(());
    }
    let state = status.location;
    if !status.initialized {
        println!("Start the local Flock daemon to initialize its database.");
        return Ok(());
    }
    println!("Database ({})  {}", status.source, state.path.display());
    println!("Default  {}", state.default_path.display());
    if let Some(reason) = state.fallback_reason {
        println!("{reason}");
    }
    if let Some(reason) = status.unavailable {
        println!("{reason}");
    }
    if let Some(target) = state.pending_path {
        println!("Pending  {}", target.display());
        if let Some(reason) = state.migration_error {
            println!("Move paused. {reason}");
            println!("Fix the problem and schedule again, or run flock database cancel.");
        } else {
            println!("Restart the daemon to apply. The current database will remain as a backup.");
        }
    }
    Ok(())
}

use super::{CliTarget, Result, Subcommand, json, print_output, record_cli_stdout};
use flock_hub::plugins::{self, Change};
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum Action {
    /// Show discovered packages, versions and startup diagnostics
    List,
    /// Install or upgrade one package, optionally from a trusted local npm archive
    Install {
        #[arg(value_enum)]
        adapter: CliTarget,
        #[arg(long)]
        from: Option<PathBuf>,
    },
    Enable {
        adapter: CliTarget,
    },
    Disable {
        adapter: CliTarget,
    },
    /// Restore the previous successfully installed package
    Rollback {
        adapter: CliTarget,
    },
    /// Remove a managed package while preserving client settings and history
    Uninstall {
        adapter: CliTarget,
    },
}

pub(crate) fn run(action: Action, json_out: bool) -> Result<()> {
    let (name, change) = match action {
        Action::List => {
            let rows = plugins::list();
            print_output(&json!(rows), json_out, |_| {
                for row in rows {
                    println!(
                        "{:<14} {:<10} {}",
                        row["adapter"].as_str().unwrap(),
                        row["state"].as_str().unwrap(),
                        row["detail"].as_str().unwrap()
                    );
                }
            });
            return Ok(());
        }
        Action::Install { adapter, from } => (adapter, Change::Install(from)),
        Action::Enable { adapter } => (adapter, Change::Enable),
        Action::Disable { adapter } => (adapter, Change::Disable),
        Action::Rollback { adapter } => (adapter, Change::Rollback),
        Action::Uninstall { adapter } => (adapter, Change::Uninstall),
    };
    let row = plugins::change(name.into(), change)?;
    print_output(&row, json_out, |v| {
        println!(
            "{} {}. Restart the Hub to refresh adapters.",
            v["adapter"].as_str().unwrap(),
            v["state"].as_str().unwrap()
        );
        if let Some(warning) = v["cleanup_warning"].as_str() {
            println!("Cleanup pending: {warning}");
        }
    });
    Ok(())
}

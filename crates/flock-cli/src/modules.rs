//! Optional module management commands for the Hub API (`/api/v1/modules*`).

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use clap::{Subcommand, ValueEnum};
use flock_core::{
    ModuleActionRequest, ModuleActionResponse, ModuleId, ModuleInstallSource,
    ModuleStatusSnapshot,
};
use reqwest::{Client, Request, Response, StatusCode, Url};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ModuleSourceArg {
    Npm,
    Release,
}

impl From<ModuleSourceArg> for ModuleInstallSource {
    fn from(value: ModuleSourceArg) -> Self {
        match value {
            ModuleSourceArg::Npm => Self::Npm,
            ModuleSourceArg::Release => Self::Release,
        }
    }
}

#[derive(Debug, Clone, Subcommand)]
pub enum ModuleAction {
    /// List available optional modules and their status
    List,
    /// Show detailed status for one module or all modules
    Status {
        /// Module ID: worktree (wt), memory, or iroh
        id: Option<String>,
    },
    /// Install an optional module from npm or GitHub Release
    Install {
        /// Module ID: worktree (wt), memory, or iroh
        id: String,
        /// Preferred installation source (npm or release)
        #[arg(long, value_enum)]
        source: Option<ModuleSourceArg>,
        /// Specific version to install (optional)
        #[arg(long, value_parser = parse_version)]
        version: Option<String>,
    },
    /// Uninstall a managed optional module
    Uninstall {
        /// Module ID: worktree (wt), memory, or iroh
        id: String,
    },
    /// Enable an optional module
    Enable {
        /// Module ID: worktree (wt), memory, or iroh
        id: String,
    },
    /// Disable an optional module
    Disable {
        /// Module ID: worktree (wt), memory, or iroh
        id: String,
    },
    /// Update one installed module, or enabled installed modules when omitted
    Update {
        /// Module ID: worktree (wt), memory, or iroh (omit to update enabled modules)
        id: Option<String>,
        /// Preferred update source (npm or release)
        #[arg(long, value_enum)]
        source: Option<ModuleSourceArg>,
        /// Specific version to update to (optional)
        #[arg(long, value_parser = parse_version)]
        version: Option<String>,
    },
}

pub fn command_label(action: &ModuleAction) -> String {
    match action {
        ModuleAction::List => "module list".to_string(),
        ModuleAction::Status { .. } => "module status".to_string(),
        ModuleAction::Install { .. } => "module install".to_string(),
        ModuleAction::Uninstall { .. } => "module uninstall".to_string(),
        ModuleAction::Enable { .. } => "module enable".to_string(),
        ModuleAction::Disable { .. } => "module disable".to_string(),
        ModuleAction::Update { .. } => "module update".to_string(),
    }
}

fn parse_module_id(raw: &str) -> Result<ModuleId> {
    raw.parse::<ModuleId>().map_err(|err| anyhow::anyhow!("{err}"))
}

fn parse_version(raw: &str) -> Result<String, String> {
    let version = raw.trim();
    if version.is_empty() {
        return Err("--version cannot be blank".into());
    }
    Ok(version.to_owned())
}

fn action_body(source: Option<ModuleSourceArg>, version: Option<String>) -> ModuleActionRequest {
    ModuleActionRequest {
        source: source.map(Into::into),
        version,
    }
}

fn endpoint(base_url: &str, segments: &[&str]) -> Result<Url> {
    let mut url = Url::parse(base_url.trim().trim_end_matches('/')).context("invalid Hub URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected an HTTP(S) Hub URL without a query or fragment"
    );
    for segment in segments {
        ensure!(
            !matches!(*segment, "" | "." | "..") && !segment.contains(char::is_control),
            "invalid module path segment"
        );
    }
    url.path_segments_mut()
        .ok()
        .context("invalid Hub URL path")?
        .pop_if_empty()
        .extend(["api", "v1", "modules"])
        .extend(segments);
    Ok(url)
}

fn with_bearer(builder: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(token) => builder.bearer_auth(token),
        None => builder,
    }
}

fn build_request(
    client: &Client,
    base_url: &str,
    token: Option<&str>,
    action: &ModuleAction,
) -> Result<Request> {
    let builder = match action {
        ModuleAction::List | ModuleAction::Status { id: None } => {
            client.get(endpoint(base_url, &[])?)
        }
        ModuleAction::Status { id: Some(id) } => {
            let module_id = parse_module_id(id)?;
            client.get(endpoint(base_url, &[module_id.as_str()])?)
        }
        ModuleAction::Install {
            id,
            source,
            version,
        } => {
            let module_id = parse_module_id(id)?;
            let body = action_body(*source, version.clone());
            let req = client.post(endpoint(base_url, &[module_id.as_str(), "install"])?);
            if body.source.is_some() || body.version.is_some() {
                req.json(&body)
            } else {
                req.json(&serde_json::json!({}))
            }
        }
        ModuleAction::Uninstall { id } => {
            let module_id = parse_module_id(id)?;
            client.post(endpoint(base_url, &[module_id.as_str(), "uninstall"])?)
        }
        ModuleAction::Enable { id } => {
            let module_id = parse_module_id(id)?;
            client.post(endpoint(base_url, &[module_id.as_str(), "enable"])?)
        }
        ModuleAction::Disable { id } => {
            let module_id = parse_module_id(id)?;
            client.post(endpoint(base_url, &[module_id.as_str(), "disable"])?)
        }
        ModuleAction::Update {
            id: Some(id),
            source,
            version,
        } => {
            let module_id = parse_module_id(id)?;
            let body = action_body(*source, version.clone());
            let req = client.post(endpoint(base_url, &[module_id.as_str(), "update"])?);
            if body.source.is_some() || body.version.is_some() {
                req.json(&body)
            } else {
                req.json(&serde_json::json!({}))
            }
        }
        ModuleAction::Update { id: None, .. } => {
            client.get(endpoint(base_url, &[])?)
        }
    };
    Ok(with_bearer(builder, token).build()?)
}

fn transport_error(base_url: &str, error: reqwest::Error) -> anyhow::Error {
    let base_url = base_url.trim();
    let mut message = if error.is_timeout() {
        format!("Request to the Hub at {base_url} timed out")
    } else if error.is_connect() {
        format!("Cannot connect to the Hub at {base_url}")
    } else {
        format!("Failed to contact the Hub module API at {base_url}")
    };
    if error.is_connect() {
        message
            .push_str(". Start it with `flock daemon` or `flock service start`, or check --url.");
    }
    anyhow::Error::new(error.without_url()).context(message)
}

const MAX_ERROR_BYTES: usize = 4096;

fn format_http_error(status: StatusCode, body: &str) -> anyhow::Error {
    let mut message = format!("Hub module API returned HTTP {status}");
    let trimmed = body.trim();
    if let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(trimmed) {
        for key in ["error", "message", "detail", "install_hint"] {
            if let Some(val) = fields.get(key).and_then(Value::as_str) {
                let val = val.trim();
                if !val.is_empty() {
                    message.push_str(&format!("\n{val}"));
                }
            }
        }
    } else if !trimmed.is_empty() {
        message.push_str(&format!("\n{trimmed}"));
    }
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        message.push_str(
            "\nModule management actions require local admin auth (check FLOCK_ADMIN_TOKEN or admin.token).",
        );
    }
    anyhow::anyhow!(message)
}

async fn read_json_response(mut response: Response) -> Result<Value> {
    let status = response.status();
    if status.is_success() {
        return response
            .json()
            .await
            .context("invalid JSON in Hub module response");
    }

    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let take = chunk.len().min(MAX_ERROR_BYTES - bytes.len());
        bytes.extend_from_slice(&chunk[..take]);
        if bytes.len() == MAX_ERROR_BYTES {
            break;
        }
    }
    if let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    Err(format_http_error(status, &String::from_utf8_lossy(&bytes)))
}

fn opt_str(value: Option<&str>) -> &str {
    value.filter(|s| !s.is_empty()).unwrap_or("-")
}

fn format_module_list(items: &[ModuleStatusSnapshot]) -> String {
    if items.is_empty() {
        return "No modules reported.".to_string();
    }
    let header = [
        "ID",
        "NAME",
        "INSTALLED",
        "ENABLED",
        "RUNNING",
        "SOURCE",
        "VERSION",
        "UPDATE",
        "PACKAGE",
    ];
    let mut widths = header.map(str::len);
    let mut rows = vec![header.map(String::from)];
    for item in items {
        let update_cell = if item.update_available {
            item.latest_version
                .as_deref()
                .map(|v| format!("yes ({v})"))
                .unwrap_or_else(|| "yes".to_string())
        } else {
            "no".to_string()
        };
        let row = [
            item.id.to_string(),
            item.descriptor.display_name.clone(),
            item.installed.to_string(),
            item.enabled.to_string(),
            item.running.to_string(),
            item.install_source
                .map(|s| s.to_string())
                .unwrap_or_else(|| "-".to_string()),
            opt_str(item.version.as_deref()).to_string(),
            update_cell,
            item.descriptor.npm_package.clone(),
        ];
        for (w, cell) in widths.iter_mut().zip(&row) {
            *w = (*w).max(cell.chars().count());
        }
        rows.push(row);
    }
    rows.into_iter()
        .map(|row| {
            row.into_iter()
                .zip(widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_module_status(item: &ModuleStatusSnapshot) -> String {
    let mut lines = vec![
        format!(
            "module={} name=\"{}\" installed={} enabled={} running={}",
            item.id, item.descriptor.display_name, item.installed, item.enabled, item.running
        ),
        format!("  description={}", item.descriptor.description),
        format!(
            "  package={} binary={} standalone={}",
            item.descriptor.npm_package,
            item.descriptor.binary_name,
            item.descriptor.standalone_capable
        ),
    ];
    if !item.descriptor.cli_aliases.is_empty() {
        lines.push(format!(
            "  cli_aliases={}",
            item.descriptor.cli_aliases.join(",")
        ));
    }
    if !item.descriptor.dependencies.is_empty() {
        lines.push(format!(
            "  dependencies={}",
            item.descriptor.dependencies.join(", ")
        ));
    }
    if !item.descriptor.mcp_tools.is_empty() {
        lines.push(format!(
            "  mcp_tools={}",
            item.descriptor.mcp_tools.join(",")
        ));
    }
    lines.push(format!(
        "  source={} version={} latest={} update_available={}",
        item.install_source
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".to_string()),
        opt_str(item.version.as_deref()),
        opt_str(item.latest_version.as_deref()),
        item.update_available
    ));
    if item.binary_path.is_some() || item.port.is_some() {
        lines.push(format!(
            "  binary_path={} port={}",
            opt_str(item.binary_path.as_deref()),
            item.port
                .map(|p| p.to_string())
                .unwrap_or_else(|| "-".to_string())
        ));
    }
    if item.installing {
        lines.push(format!(
            "  installing=true progress={}%",
            item.install_progress.unwrap_or(0)
        ));
    }
    if item.existing_data_detected {
        let count = item
            .existing_data_count
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".to_string());
        lines.push(format!(
            "  existing_data_detected=true count={count} (install with `flock module install {}`)",
            item.id
        ));
    }
    if let Some(err) = item.last_error.as_deref().filter(|s| !s.is_empty()) {
        lines.push(format!("  last_error={err}"));
    }
    lines.join("\n")
}

fn format_module_action(resp: &ModuleActionResponse) -> String {
    format!(
        "module={} installed={} enabled={} running={} installing={} source={} version={} message={}",
        resp.id,
        resp.installed,
        resp.enabled,
        resp.running,
        resp.installing,
        resp.install_source
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".to_string()),
        opt_str(resp.version.as_deref()),
        resp.message
    )
}

fn render_statuses_json_or_text(payload: Value, detail: bool, json_out: bool) -> Result<String> {
    if json_out {
        return Ok(serde_json::to_string_pretty(&payload)?);
    }
    let items: Vec<ModuleStatusSnapshot> = match serde_json::from_value(payload.clone()) {
        Ok(list) => list,
        Err(_) => return Ok(serde_json::to_string_pretty(&payload)?),
    };
    if detail {
        if items.is_empty() {
            Ok("No modules reported.".to_string())
        } else {
            Ok(items
                .iter()
                .map(format_module_status)
                .collect::<Vec<_>>()
                .join("\n\n"))
        }
    } else {
        Ok(format_module_list(&items))
    }
}

fn render_single_status(payload: Value, json_out: bool) -> Result<String> {
    if json_out {
        return Ok(serde_json::to_string_pretty(&payload)?);
    }
    match serde_json::from_value::<ModuleStatusSnapshot>(payload.clone()) {
        Ok(item) => Ok(format_module_status(&item)),
        Err(_) => Ok(serde_json::to_string_pretty(&payload)?),
    }
}

fn render_action(payload: Value, json_out: bool) -> Result<String> {
    if json_out {
        return Ok(serde_json::to_string_pretty(&payload)?);
    }
    match serde_json::from_value::<ModuleActionResponse>(payload.clone()) {
        Ok(resp) => Ok(format_module_action(&resp)),
        Err(_) => Ok(serde_json::to_string_pretty(&payload)?),
    }
}

// Preserve successful Hub payloads in the JSON array, even on partial failure.
async fn update_enabled<F, Fut>(
    modules: Vec<ModuleStatusSnapshot>,
    mut update: F,
) -> (Vec<Value>, usize)
where
    F: FnMut(ModuleId) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let mut results = Vec::new();
    let mut failures = 0;
    for module in modules {
        let id = module.id;
        if module.installing {
            results.push(serde_json::json!({"id": id, "skipped": "installing"}));
        } else if module.installed && module.enabled {
            match update(id).await {
                Ok(payload) => results.push(payload),
                Err(err) => {
                    failures += 1;
                    results.push(serde_json::json!({"id": id, "error": format!("{err:#}")}));
                }
            }
        }
    }
    (results, failures)
}

pub async fn handle_module_command(
    action: ModuleAction,
    base_url: &str,
    token: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let output = match &action {
        ModuleAction::Update {
            id: None,
            source,
            version,
        } => {
            let req = build_request(&client, base_url, token, &action)?;
            let resp = client
                .execute(req)
                .await
                .map_err(|err| transport_error(base_url, err))?;
            let list_payload = read_json_response(resp).await?;
            let modules: Vec<ModuleStatusSnapshot> =
                serde_json::from_value(list_payload).context("invalid module list payload")?;
            let (results, failures) = update_enabled(modules, |id| {
                let single_action = ModuleAction::Update {
                    id: Some(id.as_str().to_string()),
                    source: *source,
                    version: version.clone(),
                };
                let client = &client;
                async move {
                    let req = build_request(client, base_url, token, &single_action)?;
                    let resp = client
                        .execute(req)
                        .await
                        .map_err(|err| transport_error(base_url, err))?;
                    read_json_response(resp).await
                }
            })
            .await;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else if results.is_empty() {
                println!("No enabled modules to update.");
            } else {
                for item in results {
                    if let Some(reason) = item["skipped"].as_str() {
                        println!(
                            "module={} skipped={reason}",
                            item["id"].as_str().unwrap_or("-")
                        );
                    } else if let Some(error) = item["error"].as_str() {
                        println!("module={} error={error}", item["id"].as_str().unwrap_or("-"));
                    } else {
                        println!("{}", render_action(item, false)?);
                    }
                }
            }
            ensure!(failures == 0, "{failures} module update request(s) failed");
            return Ok(());
        }
        ModuleAction::List => {
            let req = build_request(&client, base_url, token, &action)?;
            let resp = client
                .execute(req)
                .await
                .map_err(|err| transport_error(base_url, err))?;
            let payload = read_json_response(resp).await?;
            render_statuses_json_or_text(payload, false, json_out)?
        }
        ModuleAction::Status { id: None } => {
            let req = build_request(&client, base_url, token, &action)?;
            let resp = client
                .execute(req)
                .await
                .map_err(|err| transport_error(base_url, err))?;
            let payload = read_json_response(resp).await?;
            render_statuses_json_or_text(payload, true, json_out)?
        }
        ModuleAction::Status { id: Some(_) }
        | ModuleAction::Enable { .. }
        | ModuleAction::Disable { .. } => {
            let req = build_request(&client, base_url, token, &action)?;
            let resp = client
                .execute(req)
                .await
                .map_err(|err| transport_error(base_url, err))?;
            let payload = read_json_response(resp).await?;
            render_single_status(payload, json_out)?
        }
        ModuleAction::Install { .. }
        | ModuleAction::Uninstall { .. }
        | ModuleAction::Update { id: Some(_), .. } => {
            let req = build_request(&client, base_url, token, &action)?;
            let resp = client
                .execute(req)
                .await
                .map_err(|err| transport_error(base_url, err))?;
            let payload = read_json_response(resp).await?;
            render_action(payload, json_out)?
        }
    };

    println!("{output}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use flock_core::ModuleId;
    use serde_json::json;

    #[derive(Parser)]
    struct TestCli {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: ModuleAction,
    }

    fn sample_snapshot(id: ModuleId, installed: bool, enabled: bool) -> ModuleStatusSnapshot {
        ModuleStatusSnapshot {
            id,
            descriptor: id.descriptor(),
            installed,
            enabled,
            running: installed && enabled,
            install_source: installed.then_some(ModuleInstallSource::Npm),
            binary_path: installed.then(|| format!("/opt/{}", id.binary_filename())),
            version: installed.then(|| "0.4.0-beta.7".to_string()),
            latest_version: Some("0.4.0-beta.8".to_string()),
            update_available: installed,
            installing: false,
            install_progress: None,
            last_error: None,
            existing_data_detected: !installed && id == ModuleId::Memory,
            existing_data_count: (!installed && id == ModuleId::Memory).then_some(12),
            port: (installed && enabled).then_some(48123),
        }
    }

    #[tokio::test]
    async fn batch_update_reports_failures_skips_busy_and_continues() {
        let mut busy = sample_snapshot(ModuleId::Iroh, true, true);
        busy.installing = true;
        let modules = vec![
            sample_snapshot(ModuleId::Worktree, true, true),
            busy,
            sample_snapshot(ModuleId::Memory, true, true),
        ];
        let (results, failures) = update_enabled(modules, |id| async move {
            ensure!(id != ModuleId::Worktree, "rejected");
            Ok(json!({"id": id, "installing": true}))
        })
        .await;
        assert_eq!(failures, 1);
        assert_eq!(
            results,
            vec![
                json!({"id": "worktree", "error": "rejected"}),
                json!({"id": "iroh", "skipped": "installing"}),
                json!({"id": "memory", "installing": true}),
            ]
        );
        let inactive = vec![
            sample_snapshot(ModuleId::Worktree, true, false),
            sample_snapshot(ModuleId::Memory, false, false),
        ];
        let (results, _) = update_enabled(inactive, |_| async { panic!("inactive") }).await;
        assert!(results.is_empty());
    }

    #[test]
    fn rejects_explicit_blank_version() {
        for action in ["install", "update"] {
            assert!(TestCli::try_parse_from(["module", action, "wt", "--version", " \t"]).is_err());
        }
        assert!(TestCli::try_parse_from(["module", "update", "--version", " "]).is_err());
    }

    #[test]
    fn parses_all_module_subcommands_and_flags() {
        let cli = TestCli::try_parse_from(["module", "list", "--json"]).unwrap();
        assert!(cli.json);
        assert!(matches!(cli.action, ModuleAction::List));

        let cli = TestCli::try_parse_from(["module", "status"]).unwrap();
        assert!(matches!(cli.action, ModuleAction::Status { id: None }));

        let cli = TestCli::try_parse_from(["module", "status", "wt"]).unwrap();
        assert!(matches!(cli.action, ModuleAction::Status { id: Some(id) } if id == "wt"));

        let cli = TestCli::try_parse_from([
            "module",
            "install",
            "worktree",
            "--source",
            "npm",
            "--version",
            "0.4.0-beta.7",
        ])
        .unwrap();
        assert!(matches!(
            cli.action,
            ModuleAction::Install {
                id,
                source: Some(ModuleSourceArg::Npm),
                version: Some(v)
            } if id == "worktree" && v == "0.4.0-beta.7"
        ));

        let cli = TestCli::try_parse_from(["module", "uninstall", "memory"]).unwrap();
        assert!(matches!(cli.action, ModuleAction::Uninstall { id } if id == "memory"));

        let cli = TestCli::try_parse_from(["module", "enable", "iroh"]).unwrap();
        assert!(matches!(cli.action, ModuleAction::Enable { id } if id == "iroh"));

        let cli = TestCli::try_parse_from(["module", "disable", "worktree"]).unwrap();
        assert!(matches!(cli.action, ModuleAction::Disable { id } if id == "worktree"));

        let cli = TestCli::try_parse_from(["module", "update"]).unwrap();
        assert!(matches!(cli.action, ModuleAction::Update { id: None, .. }));

        let cli = TestCli::try_parse_from([
            "module",
            "update",
            "memory",
            "--source",
            "release",
            "--json",
        ])
        .unwrap();
        assert!(cli.json);
        assert!(matches!(
            cli.action,
            ModuleAction::Update {
                id: Some(id),
                source: Some(ModuleSourceArg::Release),
                version: None,
            } if id == "memory"
        ));
    }

    #[test]
    fn builds_expected_urls_and_request_bodies() {
        let client = Client::new();
        let req = build_request(
            &client,
            "http://127.0.0.1:47200",
            Some("tok-admin"),
            &ModuleAction::Install {
                id: "wt".to_string(),
                source: Some(ModuleSourceArg::Npm),
                version: Some("0.4.0-beta.7".to_string()),
            },
        )
        .unwrap();
        assert_eq!(req.method().as_str(), "POST");
        assert_eq!(
            req.url().as_str(),
            "http://127.0.0.1:47200/api/v1/modules/worktree/install"
        );
        assert_eq!(
            req.headers()
                .get(reqwest::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer tok-admin")
        );
        let body: Value = serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body, json!({"source": "npm", "version": "0.4.0-beta.7"}));

        let err = build_request(
            &client,
            "http://127.0.0.1:47200",
            None,
            &ModuleAction::Enable {
                id: "unknown".to_string(),
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("unknown module"));
    }

    #[test]
    fn renders_list_status_and_action_outputs() {
        let list = vec![
            sample_snapshot(ModuleId::Worktree, true, true),
            sample_snapshot(ModuleId::Memory, false, false),
            sample_snapshot(ModuleId::Iroh, false, false),
        ];
        let table = format_module_list(&list);
        assert!(table.contains("@flock-hub/worktree"));
        assert!(table.contains("yes (0.4.0-beta.8)"));
        assert!(table.contains("memory"));
        assert!(table.contains("iroh"));

        let detail = format_module_status(&list[1]);
        assert!(detail.contains("existing_data_detected=true count=12"));
        assert!(detail.contains("flock module install memory"));
        assert!(detail.contains("mcp_tools=flock_memory"));

        let wt_detail = format_module_status(&list[0]);
        assert!(wt_detail.contains("cli_aliases=wt"));
        assert!(wt_detail.contains("port=48123"));

        let action_resp = ModuleActionResponse {
            id: ModuleId::Worktree,
            installed: true,
            enabled: true,
            running: true,
            installing: false,
            install_source: Some(ModuleInstallSource::Npm),
            binary_path: Some("/opt/flock-worktree".to_string()),
            version: Some("0.4.0-beta.7".to_string()),
            message: "installed".to_string(),
        };
        let rendered = format_module_action(&action_resp);
        assert!(rendered.contains("module=worktree"));
        assert!(rendered.contains("installed=true"));
        assert!(rendered.contains("message=installed"));
    }

    #[test]
    fn http_error_surfaces_admin_hint_on_auth_failure() {
        let err = format_http_error(
            StatusCode::UNAUTHORIZED,
            r#"{"error":"admin auth required"}"#,
        );
        let text = err.to_string();
        assert!(text.contains("HTTP 401"));
        assert!(text.contains("admin auth required"));
        assert!(text.contains("FLOCK_ADMIN_TOKEN"));
    }
}

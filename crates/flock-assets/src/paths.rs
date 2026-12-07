use flock_installer::InstallerPaths;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpConfigFormat {
    JsonMcpServers,
    JsonOpenCodeMcp,
    TomlMcpServers,
}

#[derive(Debug, Clone)]
pub struct McpScanTarget {
    pub harness: String,
    pub config_path: PathBuf,
    pub format: McpConfigFormat,
    pub root_key: String,
    pub takeover_supported: bool,
    pub source_note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SkillScanTarget {
    pub harness: String,
    pub skills_dir: PathBuf,
    pub takeover_supported: bool,
    pub source_note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AssetPaths {
    pub installer: InstallerPaths,
}

impl AssetPaths {
    pub fn from_env() -> Self {
        Self {
            installer: InstallerPaths::from_env(),
        }
    }

    pub fn for_sandbox(
        home_dir: PathBuf,
        flock_home: PathBuf,
        dsh_home: PathBuf,
        gemini_home: PathBuf,
        repo_root: PathBuf,
    ) -> Self {
        Self {
            installer: InstallerPaths::for_sandbox(
                home_dir,
                flock_home,
                dsh_home,
                gemini_home,
                repo_root,
            ),
        }
    }

    pub fn flock_home(&self) -> &PathBuf {
        &self.installer.flock_home
    }

    pub fn mcp_library_path(&self) -> PathBuf {
        self.installer.flock_home.join("mcp-library.json")
    }

    pub fn mcp_cache_path(&self) -> PathBuf {
        self.installer.flock_home.join("mcp-cache.json")
    }

    pub fn skill_library_path(&self) -> PathBuf {
        self.installer.flock_home.join("skill-library.json")
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.installer.flock_home.join("skills")
    }

    pub fn assets_stash_path(&self) -> PathBuf {
        self.installer.flock_home.join("assets-stash.json")
    }

    pub fn skill_backups_dir(&self) -> PathBuf {
        self.installer.flock_home.join("skill-backups")
    }

    /// Returns all MCP config files to scan across the 6 harnesses.
    /// Zero-Interference Redline: NEVER reads or writes `~/.gemini/config/config.json`
    /// and NEVER mutates user-written `cordis.patch.yml`.
    pub fn mcp_scan_targets(&self) -> Vec<McpScanTarget> {
        let mut targets = vec![
            McpScanTarget {
                harness: "claude".to_string(),
                config_path: self.installer.claude_config_path(),
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "codex".to_string(),
                config_path: self.installer.codex_config_path(),
                format: McpConfigFormat::TomlMcpServers,
                root_key: "mcp_servers".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "opencode".to_string(),
                config_path: self.installer.opencode_config_path(),
                format: McpConfigFormat::JsonOpenCodeMcp,
                root_key: "mcp".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "gemini".to_string(),
                config_path: self.installer.gemini_settings_path(),
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "antigravity".to_string(),
                config_path: self
                    .installer
                    .gemini_home
                    .join("antigravity")
                    .join("mcp_config.json"),
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "antigravity".to_string(),
                config_path: self
                    .installer
                    .gemini_home
                    .join("config")
                    .join("plugins")
                    .join("migrated-settings")
                    .join("mcp_config.json"),
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("migrated-settings plugin".to_string()),
            },
        ];

        // Scan additional Antigravity plugin mcp_config.json files read-only (excluding flock & migrated-settings)
        let plugins_dir = self.installer.gemini_home.join("config").join("plugins");
        if let Ok(entries) = std::fs::read_dir(&plugins_dir) {
            let mut extra_paths: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    if !path.is_dir() {
                        return None;
                    }
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name == "flock" || name == "migrated-settings" || name.starts_with('.') {
                        return None;
                    }
                    let cfg = path.join("mcp_config.json");
                    cfg.is_file().then_some((name, cfg))
                })
                .collect();
            extra_paths.sort_by(|a, b| a.0.cmp(&b.0));
            for (plugin_name, cfg) in extra_paths {
                targets.push(McpScanTarget {
                    harness: "antigravity".to_string(),
                    config_path: cfg,
                    format: McpConfigFormat::JsonMcpServers,
                    root_key: "mcpServers".to_string(),
                    takeover_supported: false,
                    source_note: Some(format!("plugin:{plugin_name} (read-only)")),
                });
            }
        }

        // Scan DSH mcp.json files if present (read-only)
        for dsh_mcp in [
            self.installer.dsh_home.join("mcp.json"),
            self.installer.dsh_profile_dir().join("mcp.json"),
        ] {
            if dsh_mcp.is_file() {
                targets.push(McpScanTarget {
                    harness: "dsh".to_string(),
                    config_path: dsh_mcp,
                    format: McpConfigFormat::JsonMcpServers,
                    root_key: "mcpServers".to_string(),
                    takeover_supported: false,
                    source_note: Some("DSH mcp.json (read-only)".to_string()),
                });
            }
        }

        targets
    }

    /// Canonical writable skill directory per harness (NEVER `~/.agents/skills/`).
    pub fn canonical_skill_dir(&self, harness: &str) -> Option<PathBuf> {
        match harness {
            "claude" => Some(self.installer.claude_dir().join("skills")),
            "codex" => Some(self.installer.codex_dir().join("skills")),
            "dsh" => Some(self.installer.dsh_home.join("skills")),
            "opencode" => Some(self.installer.opencode_dir().join("skills")),
            "gemini" => Some(self.installer.gemini_home.join("skills")),
            "antigravity" => Some(self.installer.gemini_home.join("config").join("skills")),
            _ => None,
        }
    }

    /// Returns all skill directories to scan across the 6 harnesses.
    pub fn skill_scan_targets(&self) -> Vec<SkillScanTarget> {
        let mut targets = vec![
            SkillScanTarget {
                harness: "claude".to_string(),
                skills_dir: self.installer.claude_dir().join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "codex".to_string(),
                skills_dir: self.installer.codex_dir().join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "dsh".to_string(),
                skills_dir: self.installer.dsh_home.join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "opencode".to_string(),
                skills_dir: self.installer.opencode_dir().join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "gemini".to_string(),
                skills_dir: self.installer.gemini_home.join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "antigravity".to_string(),
                skills_dir: self.installer.gemini_home.join("config").join("skills"),
                takeover_supported: true,
                source_note: None,
            },
        ];

        // Also scan Antigravity migrated-settings skills as read-only discovery source
        let migrated_skills = self
            .installer
            .gemini_home
            .join("config")
            .join("plugins")
            .join("migrated-settings")
            .join("skills");
        if migrated_skills.is_dir() {
            targets.push(SkillScanTarget {
                harness: "antigravity".to_string(),
                skills_dir: migrated_skills,
                takeover_supported: false,
                source_note: Some("migrated-settings plugin (read-only)".to_string()),
            });
        }

        targets
    }
}

use flock_core::paths::DEFAULT_FLOCK_ADDR;
use flock_core::HarnessTarget;

/// Declarative description of how Flock integrates with a given AI harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessIntegrationKind {
    /// Antigravity native plugin directory (`~/.gemini/config/plugins/flock`).
    AntigravityPlugin,
    /// DeepSeek Harness Desktop symlink + fenced `cordis.patch.yml` block.
    DshDesktopCordis,
    /// External/pluggable adapter crate integration (e.g. `flock-adapter-claude`, `flock-adapter-codex`).
    ExternalAdapter,
}

/// Static declarative metadata for a supported Flock harness.
#[derive(Debug, Clone, Copy)]
pub struct HarnessDescriptor {
    pub id: &'static str,
    pub peer_id: &'static str,
    pub name: &'static str,
    pub target: HarnessTarget,
    pub cli_binary: Option<&'static str>,
    pub cli_binary_aliases: &'static [&'static str],
    pub supports_gui: bool,
    pub supports_cli: bool,
    pub integration: HarnessIntegrationKind,
}

/// Canonical registry of harnesses supported by Flock.
pub const HARNESS_REGISTRY: &[HarnessDescriptor] = &[
    HarnessDescriptor {
        id: "antigravity",
        peer_id: "antigravity",
        name: "Antigravity",
        target: HarnessTarget::Antigravity,
        cli_binary: Some("agy"),
        cli_binary_aliases: &["agy"],
        supports_gui: true,
        supports_cli: true,
        integration: HarnessIntegrationKind::AntigravityPlugin,
    },
    HarnessDescriptor {
        id: "dsh_desktop",
        peer_id: "dsh",
        name: "DeepSeek Harness Desktop",
        target: HarnessTarget::DshDesktop,
        cli_binary: None,
        cli_binary_aliases: &[],
        supports_gui: true,
        supports_cli: false,
        integration: HarnessIntegrationKind::DshDesktopCordis,
    },
    HarnessDescriptor {
        id: "claude",
        peer_id: "claude",
        name: "Claude",
        target: HarnessTarget::Claude,
        cli_binary: Some("claude"),
        cli_binary_aliases: &["claude"],
        supports_gui: true,
        supports_cli: true,
        integration: HarnessIntegrationKind::ExternalAdapter,
    },
    HarnessDescriptor {
        id: "grok",
        peer_id: "grok",
        name: "Grok Build",
        target: HarnessTarget::Grok,
        cli_binary: Some("agent"),
        cli_binary_aliases: &["agent", "cursor-agent", "grok-build"],
        supports_gui: true,
        supports_cli: true,
        integration: HarnessIntegrationKind::ExternalAdapter,
    },
    HarnessDescriptor {
        id: "codebuddy_cn",
        peer_id: "codebuddy_cn",
        name: "CodeBuddy CN",
        target: HarnessTarget::CodeBuddyCn,
        cli_binary: Some("buddycn"),
        cli_binary_aliases: &["buddycn"],
        supports_gui: true,
        supports_cli: true,
        integration: HarnessIntegrationKind::ExternalAdapter,
    },
    HarnessDescriptor {
        id: "zcode",
        peer_id: "zcode",
        name: "ZCode",
        target: HarnessTarget::ZCode,
        cli_binary: Some("zcode"),
        cli_binary_aliases: &["zcode", "zc"],
        supports_gui: true,
        supports_cli: true,
        integration: HarnessIntegrationKind::ExternalAdapter,
    },
    HarnessDescriptor {
        id: "qoder",
        peer_id: "qoder",
        name: "Qoder",
        target: HarnessTarget::Qoder,
        cli_binary: Some("qoder"),
        cli_binary_aliases: &["qoder", "qodercli", "qoderclicn"],
        supports_gui: true,
        supports_cli: true,
        integration: HarnessIntegrationKind::ExternalAdapter,
    },
    HarnessDescriptor {
        id: "kimi",
        peer_id: "kimi",
        name: "Kimi Code",
        target: HarnessTarget::Kimi,
        cli_binary: Some("kimi"),
        cli_binary_aliases: &["kimi"],
        supports_gui: false,
        supports_cli: true,
        integration: HarnessIntegrationKind::ExternalAdapter,
    },
    HarnessDescriptor {
        id: "pi",
        peer_id: "pi",
        name: "Pi",
        target: HarnessTarget::Pi,
        cli_binary: Some("pi"),
        cli_binary_aliases: &["pi"],
        supports_gui: false,
        supports_cli: true,
        integration: HarnessIntegrationKind::ExternalAdapter,
    },
];

impl HarnessDescriptor {
    /// Looks up a harness descriptor by [`HarnessTarget`] (returns `None` for [`HarnessTarget::All`]).
    pub fn find_by_target(target: HarnessTarget) -> Option<&'static Self> {
        HARNESS_REGISTRY.iter().find(|d| d.target == target)
    }

    /// Looks up a harness descriptor by canonical harness ID (`antigravity`, `dsh_desktop`, `claude`, `grok`).
    pub fn find_by_id(id: &str) -> Option<&'static Self> {
        HARNESS_REGISTRY.iter().find(|d| d.id == id)
    }

    /// Builds the Flock Hub Streamable HTTP MCP URL for this peer with auth token wired in.
    pub fn mcp_url(&self, token: &str) -> String {
        format!(
            "http://{DEFAULT_FLOCK_ADDR}/mcp?peer={}&token={token}",
            self.peer_id
        )
    }
}

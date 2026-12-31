use flock_core::HarnessTarget;
use flock_core::paths::flock_base_url;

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

    /// Only adapters that write and inspect URL-only configurations need query auth.
    pub fn mcp_url(&self, token: &str) -> String {
        let url = format!("{}/mcp?peer={}", flock_base_url(), self.peer_id);
        match self.target {
            HarnessTarget::ChatGpt
            | HarnessTarget::Claude
            | HarnessTarget::Grok
            | HarnessTarget::ZCode => format!("{url}&token={token}"),
            _ => url,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_only_clients_retain_the_auth_query_field() {
        let grok = *HarnessDescriptor::find_by_target(HarnessTarget::Grok).unwrap();
        // Codex provides its own descriptor outside the built-in registry.
        let codex = HarnessDescriptor {
            target: HarnessTarget::ChatGpt,
            id: "chatgpt",
            peer_id: "chatgpt",
            ..grok
        };
        for client in [
            &codex,
            &grok,
            HarnessDescriptor::find_by_target(HarnessTarget::Claude).unwrap(),
            HarnessDescriptor::find_by_target(HarnessTarget::ZCode).unwrap(),
        ] {
            let url = client.mcp_url("");
            let base = flock_base_url();
            assert_eq!(url, format!("{base}/mcp?peer={}&token=", client.peer_id));
        }
    }

    #[test]
    fn header_clients_keep_auth_out_of_the_url() {
        for target in [
            HarnessTarget::Qoder,
            HarnessTarget::CodeBuddyCn,
            HarnessTarget::Pi,
            HarnessTarget::Kimi,
        ] {
            let client = HarnessDescriptor::find_by_target(target).unwrap();
            assert_eq!(
                client.mcp_url(""),
                format!("{}/mcp?peer={}", flock_base_url(), client.peer_id)
            );
        }
    }
}

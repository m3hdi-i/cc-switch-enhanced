//! Persisted Headroom sidecar settings.

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 8787;

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn default_block_telemetry() -> bool {
    true
}

fn default_fresh_dashboard_session() -> bool {
    true
}

/// Always set on the Headroom child: litellm then uses its bundled model cost map instead
/// of downloading one from GitHub at import time (about 6 s off every start).
pub const LITELLM_LOCAL_COST_MAP_ENV: (&str, &str) = ("LITELLM_LOCAL_MODEL_COST_MAP", "True");

/// Env vars set on a Headroom process that CC Switch launches when telemetry blocking is on.
pub const TELEMETRY_OFF_ENV: [(&str, &str); 3] = [
    ("HEADROOM_BEACON", "off"),
    ("HEADROOM_TELEMETRY", "off"),
    ("DO_NOT_TRACK", "1"),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadroomConfig {
    /// Overrides binary auto-detection when set.
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Launch Headroom with its telemetry switched off (`TELEMETRY_OFF_ENV`).
    #[serde(default = "default_block_telemetry")]
    pub block_telemetry: bool,
    /// Reset Headroom's dashboard session whenever CC Switch starts it.
    #[serde(default = "default_fresh_dashboard_session")]
    pub fresh_dashboard_session: bool,
    /// Let Headroom poll Anthropic's usage API with Claude Code's login (off: `--no-subscription-tracking`).
    #[serde(default)]
    pub anthropic_subscription_tracking: bool,
}

impl HeadroomConfig {
    /// Extra environment to apply to a Headroom process CC Switch starts.
    pub fn spawn_env(&self) -> Vec<(&'static str, &'static str)> {
        let mut env = vec![LITELLM_LOCAL_COST_MAP_ENV];
        if self.block_telemetry {
            env.extend(TELEMETRY_OFF_ENV);
        }
        env
    }

    /// Extra `headroom proxy` arguments.
    pub fn spawn_args(&self) -> Vec<&'static str> {
        if self.anthropic_subscription_tracking {
            vec![]
        } else {
            vec!["--no-subscription-tracking"]
        }
    }
}

impl Default for HeadroomConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            port: default_port(),
            block_telemetry: default_block_telemetry(),
            fresh_dashboard_session: default_fresh_dashboard_session(),
            anthropic_subscription_tracking: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_is_8787() {
        assert_eq!(HeadroomConfig::default().port, 8787);
        assert_eq!(HeadroomConfig::default().binary_path, None);
    }

    #[test]
    fn deserializes_empty_object() {
        let c: HeadroomConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c, HeadroomConfig::default());
    }

    #[test]
    fn block_telemetry_defaults_to_true() {
        assert!(HeadroomConfig::default().block_telemetry);
        let c: HeadroomConfig = serde_json::from_str("{}").unwrap();
        assert!(c.block_telemetry);
        let env = c.spawn_env();
        assert!(env.contains(&LITELLM_LOCAL_COST_MAP_ENV));
        assert!(TELEMETRY_OFF_ENV.iter().all(|e| env.contains(e)));
    }

    #[test]
    fn block_telemetry_false_is_respected() {
        let c: HeadroomConfig = serde_json::from_str(r#"{"blockTelemetry":false}"#).unwrap();
        assert!(!c.block_telemetry);
        // The litellm switch does not depend on the telemetry toggle.
        assert_eq!(c.spawn_env(), vec![LITELLM_LOCAL_COST_MAP_ENV]);
        assert_eq!(LITELLM_LOCAL_COST_MAP_ENV.1, "True");
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains(r#""blockTelemetry":false"#));
    }

    #[test]
    fn new_flags_defaults_and_wire() {
        let c = HeadroomConfig::default();
        assert!(c.fresh_dashboard_session);
        assert!(!c.anthropic_subscription_tracking);
        assert_eq!(c.spawn_args(), vec!["--no-subscription-tracking"]);
        let c: HeadroomConfig = serde_json::from_str(
            r#"{"freshDashboardSession":false,"anthropicSubscriptionTracking":true}"#,
        )
        .unwrap();
        assert!(!c.fresh_dashboard_session);
        assert!(c.spawn_args().is_empty());
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains(r#""freshDashboardSession":false"#));
        assert!(json.contains(r#""anthropicSubscriptionTracking":true"#));
    }
}

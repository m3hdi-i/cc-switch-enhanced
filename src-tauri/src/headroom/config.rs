//! Persisted Headroom sidecar settings.

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 8787;

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn default_block_telemetry() -> bool {
    true
}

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
}

impl HeadroomConfig {
    /// Extra environment to apply to a Headroom process CC Switch starts.
    pub fn spawn_env(&self) -> &'static [(&'static str, &'static str)] {
        if self.block_telemetry {
            &TELEMETRY_OFF_ENV
        } else {
            &[]
        }
    }
}

impl Default for HeadroomConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            port: default_port(),
            block_telemetry: default_block_telemetry(),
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
        assert_eq!(c.spawn_env(), &TELEMETRY_OFF_ENV);
    }

    #[test]
    fn block_telemetry_false_is_respected() {
        let c: HeadroomConfig = serde_json::from_str(r#"{"blockTelemetry":false}"#).unwrap();
        assert!(!c.block_telemetry);
        assert!(c.spawn_env().is_empty());
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains(r#""blockTelemetry":false"#));
    }
}

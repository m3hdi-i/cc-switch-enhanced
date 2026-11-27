//! Persisted Headroom sidecar settings.

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 8787;

fn default_port() -> u16 {
    DEFAULT_PORT
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadroomConfig {
    /// Overrides binary auto-detection when set.
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default = "default_port")]
    pub port: u16,
}

impl Default for HeadroomConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            port: default_port(),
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
}

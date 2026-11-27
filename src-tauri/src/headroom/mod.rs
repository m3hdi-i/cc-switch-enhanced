pub mod client;
pub mod config;
pub mod ledger;
pub mod process;
pub mod responses_view;
pub mod wire;

use std::sync::OnceLock;

/// Process-wide Headroom state. Task 7 extends this with the proxy-side pieces.
pub struct HeadroomRuntime {
    process: process::HeadroomProcess,
}

impl HeadroomRuntime {
    pub fn process(&self) -> &process::HeadroomProcess {
        &self.process
    }
}

pub fn global() -> &'static HeadroomRuntime {
    static G: OnceLock<HeadroomRuntime> = OnceLock::new();
    G.get_or_init(|| HeadroomRuntime {
        process: process::HeadroomProcess::new(),
    })
}

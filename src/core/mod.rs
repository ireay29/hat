use std::path::Path;

use serde::{Deserialize, Serialize};

use render::Renderer;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Runtime {
    ClaudeCode,
    Codex,
}

#[derive(Debug, Eq, PartialEq)]
pub struct RenderedInstruction {
    pub path: &'static Path,
    pub content: Vec<u8>,
}

impl Runtime {
    pub fn render_instruction(
        self,
        instruction: &[u8],
        existing_agents: Option<&[u8]>,
    ) -> RenderedInstruction {
        Renderer::CURRENT.instruction(self, instruction, existing_agents)
    }
}

pub(crate) fn separate_instructions(content: &mut Vec<u8>) {
    if !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    if !content.ends_with(b"\n\n") && !content.ends_with(b"\n\r\n") {
        content.push(b'\n');
    }
}

// Project paths on Unix may contain bytes that JSON strings cannot represent.
fn serialize_path<S: serde::Serializer>(
    path: &Path,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

mod agents;
pub(crate) mod authoring;
mod catalog;
pub(crate) mod error;
pub(crate) mod fsops;
mod markdown;
mod sources;
pub use sources::add as add_source;
mod import;
pub use import::import;
pub(crate) use import::{import_for_hat, import_into, infer_kind, validate_import_source};
mod scaffold;
mod sharing;
mod snapshot;
pub use sharing::export;
mod skills;
mod store;

pub(crate) use catalog::{
    AvailableHat, editable_files, editor_path, has_registered_hats, release, use_choices,
};
pub use catalog::{RegistrationChange, change_registration, check, install, list, show};
pub use error::{Error, Result};
pub use scaffold::create;
pub(crate) use scaffold::hat_id;
mod mcp;
pub use mcp::diagnostics::{mcp_check, mcp_list};
mod explain;
mod operation;
mod plan;
mod records;
mod render;
pub use explain::{asset_uses, mermaid};
mod workflow;
pub use records::{history, status_all};

pub use plan::Diagnostic;
pub use workflow::{
    AppStatus, LayerChange, LayerOutcome, SessionChanges, UseOutcome, change_layers, clean, doctor,
    recover, rollback, status, sync, sync_from, update, use_hat,
};
pub(crate) use workflow::{PlacementError, apply_reviewed_use};

pub(crate) use plan::{Plan, Stacks};

use rusqlite::Connection;
use serde::Serialize;

use super::{Error, RenderedInstruction, Result, Runtime, agents::AgentPin, mcp};
use crate::adapters::{claude_code, codex};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(into = "u32")]
#[repr(u32)]
pub(super) enum Renderer {
    V1 = 1,
}

impl From<Renderer> for u32 {
    fn from(renderer: Renderer) -> Self {
        renderer as Self
    }
}

impl Renderer {
    pub const CURRENT: Self = Self::V1;

    // Older locks always use V1, even when the default for new projects changes.
    pub const fn legacy_version() -> u32 {
        Self::V1 as u32
    }

    pub fn from_version(version: u32) -> Result<Self> {
        match version {
            1 => Ok(Self::V1),
            _ => Err(
                Error::invalid(format!("unsupported render version {version}"))
                    .with_action("Use a Hat release that supports the locked render version."),
            ),
        }
    }

    pub fn instruction(
        self,
        runtime: Runtime,
        instruction: &[u8],
        existing_agents: Option<&[u8]>,
    ) -> RenderedInstruction {
        match (self, runtime) {
            (Self::V1, Runtime::ClaudeCode) => claude_code::render_instruction(instruction),
            (Self::V1, Runtime::Codex) => codex::render_instruction(instruction, existing_agents),
        }
    }

    pub fn append_instructions(self, combined: &mut Vec<u8>, next: &[u8]) {
        match self {
            Self::V1 => {
                if !combined.is_empty() {
                    super::separate_instructions(combined);
                }
                combined.extend_from_slice(next);
            }
        }
    }

    pub fn agent(
        self,
        pin: &AgentPin,
        conn: &Connection,
        source: &str,
        runtime: Runtime,
    ) -> Result<Vec<u8>> {
        match self {
            Self::V1 => pin.render_v1(conn, source, runtime),
        }
    }

    pub fn mcp(self, definition: &mcp::Definition, runtime: Runtime) -> serde_json::Value {
        match self {
            Self::V1 => definition.render_v1(runtime),
        }
    }
}

use std::path::Path;

use crate::core::RenderedInstruction;

pub(crate) const OUTPUT: &str = ".claude/rules/hat.md";

pub(crate) fn render_instruction(instruction: &[u8]) -> RenderedInstruction {
    RenderedInstruction {
        path: Path::new(OUTPUT),
        content: instruction.to_vec(),
    }
}

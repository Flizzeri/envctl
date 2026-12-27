//! The programs that run inside the envctl workspace, as a library: the
//! runner's protocol and choices, the MCP gate's decision, and the
//! own-file hook. See `docs/workspace.md`.

pub mod client;
pub mod gate;
pub mod input;
pub mod own_file;
pub mod protocol;
pub mod runner;

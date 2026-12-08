//! Read-only git access, immutable checkpoints, and a snapshot file view.

mod blobs;
mod checkpoint;
mod cmd;
mod view;

pub use blobs::BlobStore;
pub use checkpoint::{
    CheckpointError, CheckpointOptions, checkpoint_id, create_checkpoint, is_default_ignored, is_secret_path,
    is_tool_path,
};
pub use cmd::{Git, GitCmd, GitError};
pub use view::CheckpointView;

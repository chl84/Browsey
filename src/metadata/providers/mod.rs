use super::types::ExtraMetadataSection;
use crate::render_helper::{self, Job, Reply};
use std::{sync::atomic::AtomicBool, time::Duration};

pub mod archive;
pub mod audio;
pub mod image;
mod media_probe;
pub mod pdf;
pub mod video;

const HELPER_TIMEOUT: Duration = Duration::from_secs(5);

/// Empty when the file cannot be read. Properties still shows everything else.
fn read_in_helper(job: Job) -> Vec<ExtraMetadataSection> {
    match render_helper::run(job, HELPER_TIMEOUT, &AtomicBool::new(false)) {
        Ok(Reply::Metadata(sections)) => sections,
        Ok(_) => Vec::new(),
        Err(error) => {
            tracing::debug!(?error, "no metadata from the render helper");
            Vec::new()
        }
    }
}

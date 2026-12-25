use crate::{
    commands::listing::{is_zero, ListingFacets},
    entry::FsEntry,
};
use serde::Serialize;

#[derive(Serialize, Clone, Default)]
pub struct SearchProgress {
    pub entries: Vec<FsEntry>,
    pub done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facets: Option<ListingFacets>,
    /// Sent with the final event: items passed over because their names are not
    /// valid UTF-8 and cannot be addressed safely.
    #[serde(rename = "unrepresentableNames", skip_serializing_if = "is_zero")]
    pub unrepresentable_names: usize,
}

impl SearchProgress {
    pub fn found(entries: Vec<FsEntry>) -> Self {
        Self {
            entries,
            ..Self::default()
        }
    }

    pub fn finished(facets: ListingFacets) -> Self {
        Self {
            done: true,
            facets: Some(facets),
            ..Self::default()
        }
    }
}

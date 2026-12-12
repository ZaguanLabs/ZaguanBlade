//! Symbol Index for ZaguanBlade
//!
//! Provides persistent storage and fast search for code symbols extracted
//! by tree-sitter. Uses SQLite with FTS5 for full-text search.

pub mod search;
pub mod store;

pub use search::{SearchQuery, SearchResult};
pub use store::{
    AnchorQueryMode, FileIndexRecord, FileRelationshipRecord, ModuleRelationshipAggregate,
    RelationshipIntegrityStats, RelationshipObservationKind, RelationshipTypeStats, SemanticAnchor,
    SemanticAnchorResult, SemanticAnchorSearchOutcome, SymbolReference, SymbolStore,
    SymbolStoreError, UnresolvedRelationshipTarget,
};

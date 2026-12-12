//! Tree-sitter integration for ZaguanBlade
//!
//! This module provides native Rust tree-sitter parsing for code analysis.
//! Following the Rust-first architecture principle, all parsing and symbol
//! extraction happens here in the backend for maximum performance.
//!
//! Performance targets:
//! - Parse time: <5ms for 1000 lines (vs 50ms in WASM/JS)
//! - Symbol extraction: <3ms (vs 30ms in JS)
//! - Memory: Efficient native allocation (vs browser limits)

mod parser;
mod symbol;

pub use parser::{
    ExtractionCapabilities, Language, LanguageCapability, ParserKind, SupportLevel,
    TreeSitterGrammar, TreeSitterParser,
};
pub use symbol::{
    call_form, collect_extraction_facts, extract_symbol_relationships,
    extract_symbol_relationships_with_facts, extract_symbols, extract_symbols_with_facts,
    stable_symbol_id, unresolved_reason, ExtractionFacts, Position, Range, Symbol,
    SymbolExtractor, SymbolRelationship, SymbolRelationshipType, SymbolType,
};

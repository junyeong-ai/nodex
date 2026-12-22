pub mod edge;
pub mod graph;
pub mod kind;
pub mod node;
pub mod status;

pub use edge::{
    BUILTIN_EDGE_RELATIONS, Edge, RawEdge, Reference, ReferenceLocation, ReferenceProtection,
    ReferenceSource, ReferenceSyntax, ResolvedTarget, TargetHistory, TargetRecord, UnresolvedCause,
};
pub use graph::{Graph, GraphMeta, ParseFailure};
pub use kind::Kind;
pub(crate) use kind::kind_allowed;
pub use node::{FieldParseIssue, Node, NodeMetadata, validate_explicit_id};
pub use status::Status;

//! HelixDB `#[query]` builders — one function per static label/property shape.

mod concept;
mod domain;
mod document;
mod edges;
mod engram;

pub(crate) use concept::{
    create_concept, get_concept_by_domain_and_name, get_concept_source_count,
    set_concept_source_count,
};
pub(crate) use domain::list_domains;
pub(crate) use document::{
    connect_attached_to, connect_chunk_of, connect_has_chunk, create_document, get_document,
    list_chunks, set_document_tail,
};
pub(crate) use edges::{
    connect_abstracts_to_edge, connect_edge, connect_recalls_edge,
    connect_temporal_sequence_edge, connect_temporal_sequence_edge_with_pos,
};
pub(crate) use engram::{
    create_full_engram, get_engram_activation, search_engrams_in_domain, set_engram_activation,
    set_engram_seq_ord, get_seq_state,
};

#[cfg(test)]
mod tests;

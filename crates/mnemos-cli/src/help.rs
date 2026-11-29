/// The only edge labels the link/unlink commands may write. Every constant
/// comes from `mnemos_core::edges`; typos elsewhere are invisible until a
/// traversal silently returns nothing, so this is the only allow-list.
pub fn link_labels() -> &'static [&'static str] {
    &[
        mnemos_core::edges::ATTACHED_TO,
        mnemos_core::edges::RELATED_TO,
        mnemos_core::edges::SUPERSEDES,
        mnemos_core::edges::REFERENCES,
    ]
}

/// Next order value for one source + label. Empty means the first edge is 0.
pub(crate) fn next_ord(ords: &[i64]) -> i64 {
    ords.iter()
        .copied()
        .max()
        .unwrap_or(-1)
        .saturating_add(1)
}

/// Train the learned reranker (Option B) from the feedback log.
///
/// Thin wrapper over [`mnemos_reranker::train_from_log`] (shared with the HTTP
/// mirror endpoint). Labels are per-recall, so preference pairs are built
/// across recalls (positive-reward candidates vs negative-reward candidates).
pub(crate) fn train_reranker() -> i32 {
    let log_path = std::env::var("MNEMOS_FEEDBACK_LOG")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/feedback.jsonl".to_string());
    let model_path = std::env::var("MNEMOS_RERANKER_MODEL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/reranker.json".to_string());
    match mnemos_reranker::train_from_log(&log_path, &model_path) {
        Ok(summary) => {
            println!("{}", serde_json::to_string_pretty(&summary).unwrap_or_default());
            0
        }
        Err(message) => {
            eprintln!("engram: {message}");
            1
        }
    }
}

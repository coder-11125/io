use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::memory::SessionStore;
use crate::provider::{CompletionModel, CompletionRequest, ContentBlock, Message, Role};
use crate::types::{Session, Turn};

pub struct CompactResult {
    /// Turns folded into the summary and removed from the session.
    pub turns_compacted: usize,
    /// Turns left word for word: pinned ones and the most recent `keep_recent`.
    pub turns_kept: usize,
    pub summary: String,
}

/// Which turns to summarize, given the session's pins and how many of the
/// most recent turns to leave alone. Returns the indices to summarize.
pub fn turns_to_summarize(turns: &[Turn], pinned: &[uuid::Uuid], keep_recent: usize) -> Vec<usize> {
    let recent_from = turns.len().saturating_sub(keep_recent);
    turns
        .iter()
        .enumerate()
        .filter(|(i, t)| *i < recent_from && !pinned.contains(&t.id))
        .map(|(i, _)| i)
        .collect()
}

/// Summarize the session's turns into `session.summary` and remove them.
/// Pinned turns and the last `keep_recent` turns stay in the conversation
/// word for word. `guidance` is extra instruction for the summary (from
/// `pre_compact` hooks).
pub async fn run(
    session: &Arc<Mutex<Session>>,
    provider: &Arc<dyn CompletionModel>,
    memory: &Arc<SessionStore>,
    guidance: Option<&str>,
    keep_recent: usize,
) -> anyhow::Result<CompactResult> {
    let (turns, pinned, existing_summary) = {
        let s = session.lock().await;
        (s.turns.clone(), s.pinned.clone(), s.summary.clone())
    };

    let selected = turns_to_summarize(&turns, &pinned, keep_recent);
    if selected.is_empty() {
        return Ok(CompactResult {
            turns_compacted: 0,
            turns_kept: turns.len(),
            summary: existing_summary.unwrap_or_default(),
        });
    }

    let mut history = String::new();
    for (n, &i) in selected.iter().enumerate() {
        let turn = &turns[i];
        history.push_str(&format!("=== Turn {} ===\n", n + 1));
        history.push_str(&format!("User: {}\n", turn.user_message));
        if let Some(ref reply) = turn.assistant_message {
            history.push_str(&format!("Assistant: {}\n", reply));
        }
        if !turn.tool_calls.is_empty() {
            history.push_str("Tools:\n");
            for tc in &turn.tool_calls {
                let status = if tc.success { "ok" } else { "err" };
                let args = serde_json::to_string(&tc.input).unwrap_or_default();
                history.push_str(&format!("  [{}] {}({})\n", status, tc.tool_name, args));
                if !tc.output.is_empty() {
                    // Truncate very long outputs so the summarization prompt stays reasonable.
                    let out = if tc.output.len() > 500 {
                        let mut end = 500;
                        while !tc.output.is_char_boundary(end) {
                            end -= 1;
                        }
                        format!("{}… (truncated)", &tc.output[..end])
                    } else {
                        tc.output.clone()
                    };
                    history.push_str(&format!("  => {}\n", out));
                }
            }
        }
        history.push('\n');
    }

    let prior_summary_block = existing_summary
        .as_ref()
        .map(|s| {
            format!(
                "--- PRIOR SUMMARY (covers earlier turns no longer in context) ---\n\
                {s}\n--- END PRIOR SUMMARY ---\n\n"
            )
        })
        .unwrap_or_default();

    let merge_instruction = if existing_summary.is_some() {
        "A PRIOR SUMMARY is included above. Merge it with the new conversation below into a \
        single unified summary — carry forward everything from the prior summary that is still \
        relevant; do not drop information just because it isn't repeated below.\n\n"
    } else {
        ""
    };

    let kept = turns.len() - selected.len();
    let kept_note = if kept > 0 {
        format!(
            "{kept} other turn(s) — pinned by the user or the most recent ones — stay in the \
            conversation word for word, so they are not shown here; summarize only what is \
            below.\n\n"
        )
    } else {
        String::new()
    };

    let guidance_block = guidance
        .map(|g| format!("Additional guidance for this summary:\n{g}\n\n"))
        .unwrap_or_default();

    let prompt = format!(
        "You are summarizing a coding session between a user and an AI assistant.\n\
        Produce a dense, structured summary that preserves ALL context a reader \
        would need to continue this work without having seen the original conversation.\n\n\
        {guidance_block}\
        {prior_summary_block}\
        Include:\n\
        - The overall goal / task being worked on\n\
        - Every file read, created, or modified (with key details)\n\
        - Decisions made and the reasoning behind them\n\
        - Any errors encountered and how they were resolved\n\
        - Current state: what is done and what still needs to be done\n\
        - Any important technical details (function names, types, config values, etc.)\n\n\
        {merge_instruction}\
        {kept_note}\
        Be comprehensive. Omit nothing important. Use concise prose or bullet points.\n\n\
        --- CONVERSATION (turns since the prior summary) ---\n{history}\n--- END ---\n\nSummary:"
    );

    let request = CompletionRequest {
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: prompt }],
        }],
        max_tokens: Some(4096),
        ..Default::default()
    };

    let response = provider
        .complete(request)
        .await
        .map_err(|e| anyhow::anyhow!("compact summarization failed: {e}"))?;

    let summary = response
        .content
        .iter()
        .filter_map(|b| {
            if let ContentBlock::Text { text } = b {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    if summary.trim().is_empty() {
        anyhow::bail!("model returned an empty summary — compact aborted");
    }

    let summarized: HashSet<uuid::Uuid> = selected.iter().map(|&i| turns[i].id).collect();

    let session_to_save = {
        let mut s = session.lock().await;
        s.summary = Some(summary.clone());
        // Remove exactly the summarized turns: anything added meanwhile stays.
        s.turns.retain(|t| !summarized.contains(&t.id));
        let remaining: HashSet<uuid::Uuid> = s.turns.iter().map(|t| t.id).collect();
        s.pinned.retain(|id| remaining.contains(id));
        s.updated_at = chrono::Utc::now();
        s.clone()
    };

    if let Err(e) = memory.save_session(&session_to_save).await {
        tracing::warn!("failed to save compacted session: {e}");
    }

    Ok(CompactResult {
        turns_compacted: summarized.len(),
        turns_kept: session_to_save.turns.len(),
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turns(n: usize) -> Vec<Turn> {
        (0..n)
            .map(|i| Turn {
                id: uuid::Uuid::new_v4(),
                timestamp: chrono::Utc::now(),
                user_message: format!("q{i}"),
                assistant_message: None,
                tool_calls: Vec::new(),
                usage: None,
            })
            .collect()
    }

    #[test]
    fn everything_is_summarized_by_default() {
        assert_eq!(turns_to_summarize(&turns(3), &[], 0), vec![0, 1, 2]);
    }

    #[test]
    fn pinned_and_recent_turns_are_kept() {
        let t = turns(6);
        let pinned = vec![t[1].id];
        assert_eq!(turns_to_summarize(&t, &pinned, 2), vec![0, 2, 3]);
        // Keeping more turns than exist summarizes nothing.
        assert!(turns_to_summarize(&t, &pinned, 10).is_empty());
        // Every turn pinned: nothing to do.
        let all: Vec<_> = t.iter().map(|x| x.id).collect();
        assert!(turns_to_summarize(&t, &all, 0).is_empty());
    }
}

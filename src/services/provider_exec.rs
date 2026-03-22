use std::time::Duration;

use crate::services::provider::ProviderKind;
use crate::services::{claude, codex};

/// Timeout for a single API call via CLI (2 minutes).
const EXECUTE_TIMEOUT: Duration = Duration::from_secs(120);

/// Token usage from an API call
#[derive(Clone, Debug, Default)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

pub async fn execute_simple(provider: ProviderKind, prompt: String) -> Result<String, String> {
    let (text, _usage) = execute_simple_with_usage(provider, prompt).await?;
    Ok(text)
}

/// Execute a simple prompt and return both the text result and token usage.
pub async fn execute_simple_with_usage(
    provider: ProviderKind,
    prompt: String,
) -> Result<(String, TokenUsage), String> {
    let fut = match provider {
        ProviderKind::Claude => {
            tokio::task::spawn_blocking(move || claude::execute_command_simple_json(&prompt))
        }
        ProviderKind::Codex => {
            // Codex doesn't support JSON output; estimate tokens from text
            tokio::task::spawn_blocking(move || {
                let text = codex::execute_command_simple(&prompt)?;
                let usage = TokenUsage {
                    // Rough estimate: ~4 chars per token for mixed CJK/English
                    input_tokens: (prompt.len() as u64) / 4,
                    output_tokens: (text.len() as u64) / 4,
                };
                Ok((text, usage))
            })
        }
        ProviderKind::Unsupported(name) => {
            return Err(format!("Provider '{}' is not installed", name));
        }
    };

    match tokio::time::timeout(EXECUTE_TIMEOUT, fut).await {
        Ok(join_result) => join_result.map_err(|e| format!("Task join error: {}", e))?,
        Err(_) => Err(format!(
            "API call timed out after {}s",
            EXECUTE_TIMEOUT.as_secs()
        )),
    }
}

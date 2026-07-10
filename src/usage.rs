//! Token usage normalization for proxied OpenAI-compatible calls.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cache_write_tokens: u64,
}

impl TokenUsage {
    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            cached_input_tokens: self
                .cached_input_tokens
                .saturating_add(other.cached_input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
            cache_write_tokens: self
                .cache_write_tokens
                .saturating_add(other.cache_write_tokens),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.input_tokens == 0
            && self.cached_input_tokens == 0
            && self.output_tokens == 0
            && self.cache_write_tokens == 0
    }
}

pub fn parse_usage(value: &Value) -> Option<TokenUsage> {
    let usage = value.get("usage")?;
    parse_usage_object(usage)
}

pub fn parse_usage_object(usage: &Value) -> Option<TokenUsage> {
    let input = number_field(usage, &["prompt_tokens", "input_tokens"]);
    let output = number_field(usage, &["completion_tokens", "output_tokens"]);
    let details = usage.get("prompt_tokens_details");
    let cached = details
        .and_then(|v| number_field(v, &["cached_tokens", "cache_read_tokens"]))
        .or_else(|| number_field(usage, &["cached_input_tokens", "cache_read_tokens"]))
        .unwrap_or(0);
    let cache_write = details
        .and_then(|v| number_field(v, &["cache_write_tokens", "cache_creation_tokens"]))
        .or_else(|| {
            number_field(
                usage,
                &["cache_write_tokens", "cache_creation_input_tokens"],
            )
        })
        .unwrap_or(0);

    let parsed = TokenUsage {
        input_tokens: input.unwrap_or(0),
        cached_input_tokens: cached,
        output_tokens: output.unwrap_or(0),
        cache_write_tokens: cache_write,
    };
    (!parsed.is_empty()).then_some(parsed)
}

fn number_field(value: &Value, names: &[&str]) -> Option<u64> {
    names.iter().find_map(|name| {
        value.get(*name).and_then(Value::as_u64).or_else(|| {
            value
                .get(*name)
                .and_then(Value::as_i64)
                .and_then(|n| n.try_into().ok())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_openrouter_usage_details() {
        let usage = parse_usage(&json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 25,
                "prompt_tokens_details": {
                    "cached_tokens": 40,
                    "cache_write_tokens": 10
                }
            }
        }))
        .expect("usage");

        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.cached_input_tokens, 40);
        assert_eq!(usage.output_tokens, 25);
        assert_eq!(usage.cache_write_tokens, 10);
    }

    #[test]
    fn parses_responses_style_names() {
        let usage = parse_usage(&json!({
            "usage": {
                "input_tokens": 7,
                "output_tokens": 9,
                "cached_input_tokens": 3
            }
        }))
        .expect("usage");

        assert_eq!(usage.input_tokens, 7);
        assert_eq!(usage.cached_input_tokens, 3);
        assert_eq!(usage.output_tokens, 9);
    }
}

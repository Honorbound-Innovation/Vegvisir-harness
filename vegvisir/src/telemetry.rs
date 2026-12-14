use crate::provider::TokenUsage;
use std::sync::OnceLock;
use tiktoken_rs::{
    CoreBPE, get_bpe_from_tokenizer,
    tokenizer::{Tokenizer, get_tokenizer},
};

// A tokenizer owns its vocabulary and compiled patterns. Cache by encoding
// rather than user-supplied model name to keep memory independent of catalog size.
fn tokenizer(encoding: Tokenizer) -> Option<&'static CoreBPE> {
    type Cache = OnceLock<Option<CoreBPE>>;
    static O200K: Cache = Cache::new();
    static CL100K: Cache = Cache::new();
    static P50K: Cache = Cache::new();
    static R50K: Cache = Cache::new();
    static P50K_EDIT: Cache = Cache::new();
    let cache = match encoding {
        Tokenizer::O200kBase => &O200K,
        Tokenizer::Cl100kBase => &CL100K,
        Tokenizer::P50kBase => &P50K,
        Tokenizer::Gpt2 | Tokenizer::R50kBase => &R50K,
        Tokenizer::P50kEdit => &P50K_EDIT,
    };
    cache
        .get_or_init(|| get_bpe_from_tokenizer(encoding).ok())
        .as_ref()
}

pub fn count_text_tokens(model: &str, text: &str) -> u64 {
    if text.trim().is_empty() {
        return 0;
    }
    if let Some(bpe) = get_tokenizer(model)
        .and_then(tokenizer)
        .or_else(|| tokenizer(Tokenizer::Cl100kBase))
    {
        return bpe.encode_with_special_tokens(text).len() as u64;
    }
    fallback_token_estimate(text)
}

pub fn fallback_token_estimate(text: &str) -> u64 {
    // Conservative approximation used only if the tokenizer fails to load.
    let chars = text.chars().count() as u64;
    chars.div_ceil(4).max(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenCountSource {
    ProviderReported,
    LocalTokenizer,
}

impl TokenCountSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::ProviderReported => "provider-reported",
            Self::LocalTokenizer => "local tiktoken count",
        }
    }
}

pub fn selected_usage_or_counted(
    provider_usage: Option<TokenUsage>,
    model: &str,
    input_text: &str,
    output_text: &str,
) -> (TokenUsage, TokenCountSource) {
    if let Some(usage) = provider_usage
        && usage.total() > 0
    {
        return (usage, TokenCountSource::ProviderReported);
    }
    (
        TokenUsage {
            input_tokens: count_text_tokens(model, input_text),
            output_tokens: count_text_tokens(model, output_text),
        },
        TokenCountSource::LocalTokenizer,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_counts_match_fresh_vocabularies() {
        for model in ["gpt-4o", "gpt-4", "demo-local"] {
            let fresh = tiktoken_rs::get_bpe_from_model(model)
                .or_else(|_| tiktoken_rs::cl100k_base())
                .unwrap();
            for text in ["hello", "résumé 🧭", "fn main() {}\n<|endoftext|>"] {
                let expected = fresh.encode_with_special_tokens(text).len() as u64;
                assert_eq!(count_text_tokens(model, text), expected);
                assert_eq!(count_text_tokens(model, text), expected);
            }
        }
    }
}

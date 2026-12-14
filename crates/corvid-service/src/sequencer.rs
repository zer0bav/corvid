//! Sequencer: estimate the randomness of a set of tokens (session ids, CSRF tokens…).
//!
//! This is a lightweight, offline analysis — paste a sample of tokens and get entropy
//! and character-distribution metrics. It does not replace a statistical test suite, but
//! it quickly flags low-entropy or structured tokens.

use std::collections::HashMap;

/// A per-character-position summary.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionStat {
    pub index: usize,
    /// Number of distinct byte values seen at this position.
    pub distinct: usize,
    /// Shannon entropy at this position, in bits (0..=log2(distinct)).
    pub entropy_bits: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SequencerReport {
    pub sample_count: usize,
    pub min_len: usize,
    pub max_len: usize,
    pub mean_len: f64,
    /// Count of distinct whole tokens (duplicates reduce this).
    pub distinct_tokens: usize,
    /// Size of the overall character set used across all tokens.
    pub charset_size: usize,
    /// Per-position entropy, only over positions present in every token (min_len).
    pub positions: Vec<PositionStat>,
    /// Sum of per-position entropy over the common prefix, in bits.
    pub total_entropy_bits: f64,
    /// A coarse verdict for quick triage.
    pub verdict: Verdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Too few samples to say anything.
    Insufficient,
    /// Noticeably low entropy or many duplicates — likely predictable.
    Weak,
    /// Some structure but not obviously broken.
    Moderate,
    /// High per-position entropy across the sample.
    Strong,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Insufficient => "insufficient",
            Verdict::Weak => "weak",
            Verdict::Moderate => "moderate",
            Verdict::Strong => "strong",
        }
    }
}

fn shannon_bits(counts: &HashMap<u8, usize>, total: usize) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let total = total as f64;
    counts
        .values()
        .map(|&c| {
            let p = c as f64 / total;
            -p * p.log2()
        })
        .sum()
}

/// Analyse a set of tokens. Empty tokens are ignored.
pub fn analyze(tokens: &[String]) -> SequencerReport {
    let tokens: Vec<&str> = tokens
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect();
    let sample_count = tokens.len();
    if sample_count == 0 {
        return SequencerReport {
            sample_count: 0,
            min_len: 0,
            max_len: 0,
            mean_len: 0.0,
            distinct_tokens: 0,
            charset_size: 0,
            positions: Vec::new(),
            total_entropy_bits: 0.0,
            verdict: Verdict::Insufficient,
        };
    }

    let lens: Vec<usize> = tokens.iter().map(|t| t.len()).collect();
    let min_len = *lens.iter().min().unwrap();
    let max_len = *lens.iter().max().unwrap();
    let mean_len = lens.iter().sum::<usize>() as f64 / sample_count as f64;

    let distinct_tokens = {
        let mut set: Vec<&str> = tokens.clone();
        set.sort_unstable();
        set.dedup();
        set.len()
    };

    let mut charset: HashMap<u8, ()> = HashMap::new();
    for t in &tokens {
        for &b in t.as_bytes() {
            charset.insert(b, ());
        }
    }
    let charset_size = charset.len();

    // Per-position entropy over the common prefix (min_len positions).
    let mut positions = Vec::with_capacity(min_len);
    let mut total_entropy_bits = 0.0;
    for i in 0..min_len {
        let mut counts: HashMap<u8, usize> = HashMap::new();
        for t in &tokens {
            let b = t.as_bytes()[i];
            *counts.entry(b).or_insert(0) += 1;
        }
        let entropy_bits = shannon_bits(&counts, sample_count);
        total_entropy_bits += entropy_bits;
        positions.push(PositionStat {
            index: i,
            distinct: counts.len(),
            entropy_bits,
        });
    }

    let verdict = verdict(sample_count, distinct_tokens, min_len, &positions);

    SequencerReport {
        sample_count,
        min_len,
        max_len,
        mean_len,
        distinct_tokens,
        charset_size,
        positions,
        total_entropy_bits,
        verdict,
    }
}

fn verdict(
    sample_count: usize,
    distinct_tokens: usize,
    min_len: usize,
    positions: &[PositionStat],
) -> Verdict {
    if sample_count < 8 || min_len == 0 {
        return Verdict::Insufficient;
    }
    // Duplicates in a token sample are a strong smell.
    let dup_ratio = 1.0 - (distinct_tokens as f64 / sample_count as f64);
    if dup_ratio > 0.05 {
        return Verdict::Weak;
    }
    // Mean per-position entropy, normalised against the sample ceiling log2(n).
    let ceiling = (sample_count as f64).log2().max(1.0);
    let mean_pos =
        positions.iter().map(|p| p.entropy_bits).sum::<f64>() / positions.len().max(1) as f64;
    let ratio = mean_pos / ceiling;
    if ratio < 0.5 {
        Verdict::Weak
    } else if ratio < 0.8 {
        Verdict::Moderate
    } else {
        Verdict::Strong
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_insufficient() {
        let r = analyze(&[]);
        assert_eq!(r.sample_count, 0);
        assert_eq!(r.verdict, Verdict::Insufficient);
    }

    #[test]
    fn constant_tokens_are_weak() {
        let tokens: Vec<String> = std::iter::repeat_n("AAAAAAAA".to_string(), 16).collect();
        let r = analyze(&tokens);
        assert_eq!(r.sample_count, 16);
        assert_eq!(r.distinct_tokens, 1);
        assert_eq!(r.total_entropy_bits, 0.0); // no variation anywhere
        assert_eq!(r.verdict, Verdict::Weak); // all duplicates
    }

    #[test]
    fn varied_tokens_have_entropy() {
        // 16 distinct 4-char tokens with varied characters.
        let tokens: Vec<String> = (0..16).map(|i| format!("{:04x}", i * 4099)).collect();
        let r = analyze(&tokens);
        assert_eq!(r.distinct_tokens, 16);
        assert!(r.total_entropy_bits > 0.0);
        assert_eq!(r.positions.len(), 4);
        // Each position should carry some entropy.
        assert!(r.positions.iter().any(|p| p.entropy_bits > 0.5));
    }

    #[test]
    fn whitespace_and_blank_lines_ignored() {
        let tokens = vec![
            "  abc  ".to_string(),
            "".to_string(),
            "   ".to_string(),
            "def".to_string(),
        ];
        let r = analyze(&tokens);
        assert_eq!(r.sample_count, 2); // only abc, def
        assert_eq!(r.min_len, 3);
    }
}

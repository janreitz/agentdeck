//! API list prices, used only as *weights*: subscription limits aren't billed in
//! dollars, but they scale with compute roughly like API price does, so an
//! Opus token should count for more than a Haiku token when splitting a
//! utilization percentage across sessions.

use crate::transcript::{Speed, Usage};

/// $ per million tokens.
#[derive(Debug, Clone, Copy)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_read: f64,
}

const fn p(input: f64, output: f64, cache_read: f64) -> Price {
    Price { input, output, cache_write_5m: input * 1.25, cache_write_1h: input * 2.0, cache_read }
}

/// Longest prefix wins, so list specific ids before their families.
const TABLE: &[(&str, Price)] = &[
    ("claude-fable-5-2", p(8.0, 40.0, 0.20)),
    ("claude-mythos-5-2", p(8.0, 40.0, 0.20)),
    ("claude-fable-5-1", p(10.0, 50.0, 0.25)),
    ("claude-mythos-5-1", p(10.0, 50.0, 0.25)),
    ("claude-fable-5", p(10.0, 50.0, 1.00)),
    ("claude-mythos-5", p(10.0, 50.0, 1.00)),
    ("claude-opus-5-5", p(4.0, 20.0, 0.20)),
    ("claude-opus-5", p(5.0, 25.0, 0.50)),
    ("claude-opus-4", p(5.0, 25.0, 0.50)),
    ("claude-sonnet-5-5", p(2.0, 10.0, 0.10)),
    ("claude-sonnet-5", p(2.0, 10.0, 0.20)),
    ("claude-sonnet-4", p(3.0, 15.0, 0.30)),
    ("claude-haiku-5-5", p(0.10, 0.50, 0.01)),
    ("claude-haiku-4", p(1.0, 5.0, 0.10)),
];

/// Unknown models (new releases) are weighted like the default Opus.
const FALLBACK: Price = p(4.0, 20.0, 0.20);

pub fn price(model: &str) -> Price {
    TABLE
        .iter()
        .filter(|(prefix, _)| model.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, p)| *p)
        .unwrap_or(FALLBACK)
}

/// API-equivalent cost of one request in dollars.
pub fn cost(model: &str, u: &Usage) -> f64 {
    let p = price(model);
    let (w5m, w1h) = match u.cache_creation {
        Some(c) if c.ephemeral_5m_input_tokens + c.ephemeral_1h_input_tokens > 0 => {
            (c.ephemeral_5m_input_tokens, c.ephemeral_1h_input_tokens)
        }
        _ => (u.cache_creation_input_tokens, 0),
    };
    let dollars = (u.input_tokens as f64 * p.input
        + u.output_tokens as f64 * p.output
        + w5m as f64 * p.cache_write_5m
        + w1h as f64 * p.cache_write_1h
        + u.cache_read_input_tokens as f64 * p.cache_read)
        / 1e6;
    match u.speed {
        Some(Speed::Fast) => dollars * 2.0,
        _ => dollars,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_matching() {
        assert_eq!(price("claude-sonnet-5-5").input, 2.0);
        assert_eq!(price("claude-sonnet-5").cache_read, 0.20);
        assert_eq!(price("claude-opus-4-8").input, 5.0);
        assert_eq!(price("claude-fable-5-2").output, 40.0);
        assert_eq!(price("something-new").input, FALLBACK.input);
    }
}

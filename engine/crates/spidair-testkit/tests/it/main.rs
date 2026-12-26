//! Integration tests of the `spidair-testkit` crate, one binary (`cargo nextest run -p spidair-testkit`): each former
//! `tests/<name>.rs` is module `<name>`.

mod cache_invariant;
mod mock_anthropic_cache;
mod mock_anthropic_shape;
mod mock_anthropic_slow;

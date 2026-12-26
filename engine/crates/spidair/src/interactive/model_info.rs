//! What `/model` shows of a model, from the host's resolved [`Model`] (Node's `catalog.ts` fields: the window, the
//! output limit, reasoning, images and the prices).

use spidair_tui::commands::ModelInfo;
use spidair_types::Model;

/// The panel's view of `model`. A field the catalog does not have is 0, which the panel shows as unknown.
pub(crate) fn model_info(model: &Model) -> ModelInfo {
    ModelInfo {
        provider: model.provider.clone(),
        id: model.id.clone(),
        label: model.name.clone(),
        context_window: model.context_window,
        max_output: model.max_tokens,
        reasoning: model.reasoning,
        vision: model.supports_images(),
        input_price: micros(model.cost.input),
        output_price: micros(model.cost.output),
        external: model.api == "external",
        subagent: model.subagent,
        stale: model.stale,
    }
}

/// Dollars per million tokens as millionths of a dollar (the panel's unit). Zero, negative and unknown prices are 0.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a price is a small non-negative number: the rounded product fits u64"
)]
fn micros(dollars_per_million: f64) -> u64 {
    if dollars_per_million > 0.0 {
        (dollars_per_million * 1_000_000.0).round() as u64
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::{InputModality, ModelCost};

    #[test]
    fn the_resolved_model_fills_the_panel_fields() {
        let model = Model {
            provider: "openai".into(),
            id: "gpt-5".into(),
            name: "GPT-5".into(),
            context_window: 400_000,
            max_tokens: 128_000,
            reasoning: true,
            api: "external".into(),
            subagent: Some(true),
            stale: true,
            input: vec![InputModality::Text, InputModality::Image],
            cost: ModelCost {
                input: 1.25,
                output: 10.0,
                ..ModelCost::default()
            },
            ..Model::default()
        };
        assert_eq!(
            model_info(&model),
            ModelInfo {
                provider: "openai".into(),
                id: "gpt-5".into(),
                label: "GPT-5".into(),
                context_window: 400_000,
                max_output: 128_000,
                reasoning: true,
                vision: true,
                input_price: 1_250_000,
                output_price: 10_000_000,
                external: true,
                subagent: Some(true),
                stale: true,
            }
        );
    }

    #[test]
    fn prices_become_millionths_and_unknown_is_zero() {
        assert_eq!(micros(3.0), 3_000_000);
        assert_eq!(micros(0.3), 300_000);
        assert_eq!(micros(0.0), 0);
        assert_eq!(micros(-1.0), 0);
        assert_eq!(micros(f64::NAN), 0);
    }
}

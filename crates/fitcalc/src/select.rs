use crate::estimate::{estimate, Estimate, Fit, Tunables};
use crate::model::ModelSpec;
use aangan_types::HardwareProfile;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy)]
pub struct SelectOptions {
    pub max_rows: usize,
    pub min_fit: Fit,
    pub show_all: bool,
}

impl Default for SelectOptions {
    fn default() -> Self {
        Self {
            max_rows: 6,
            min_fit: Fit::Good,
            show_all: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelPick {
    pub model_id: String,
    pub family: String,
    pub quant: String,
    pub fit: Fit,
    pub est_tok_s: f64,
    pub downloaded: bool,
    pub model: ModelSpec,
    pub estimate: Estimate,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelSelection {
    pub rows: Vec<ModelPick>,
    pub hidden_count: usize,
    pub relaxed: bool,
}

pub fn select_models(
    catalog: &[ModelSpec],
    hardware: &HardwareProfile,
    downloaded: &HashSet<String>,
    options: &SelectOptions,
) -> ModelSelection {
    let mut rows = catalog
        .iter()
        .map(|model| {
            let estimate = estimate(hardware, model, 4096, &Tunables::default());
            ModelPick {
                model_id: model.id.clone(),
                family: model_family(model),
                quant: model.quant.clone(),
                fit: estimate.fit,
                est_tok_s: estimate.decode_tps,
                downloaded: downloaded.contains(&model.id),
                model: model.clone(),
                estimate,
            }
        })
        .collect::<Vec<_>>();

    let mut downloaded_rows = rows
        .iter()
        .filter(|row| row.downloaded)
        .cloned()
        .collect::<Vec<_>>();
    sort_rows(&mut downloaded_rows);

    let mut candidates = rows
        .drain(..)
        .filter(|row| !row.downloaded)
        .collect::<Vec<_>>();

    if options.show_all {
        sort_rows(&mut candidates);
        downloaded_rows.extend(candidates);
        return ModelSelection {
            rows: downloaded_rows,
            hidden_count: 0,
            relaxed: false,
        };
    }

    let mut eligible = candidates
        .iter()
        .filter(|row| row.fit >= options.min_fit)
        .cloned()
        .collect::<Vec<_>>();
    let mut relaxed = false;
    if eligible.is_empty() && options.min_fit == Fit::Good {
        eligible = candidates
            .iter()
            .filter(|row| row.fit >= Fit::Slow)
            .cloned()
            .collect();
        relaxed = !eligible.is_empty();
    }

    let mut by_family: HashMap<String, ModelPick> = HashMap::new();
    for candidate in eligible {
        let family = candidate.family.clone();
        match by_family.get(&family) {
            Some(current) if !is_better_family_pick(&candidate, current) => {}
            _ => {
                by_family.insert(family, candidate);
            }
        }
    }

    let mut recommended = by_family.into_values().collect::<Vec<_>>();
    sort_rows(&mut recommended);
    let hidden_count = catalog
        .len()
        .saturating_sub(downloaded_rows.len() + recommended.len().min(options.max_rows));
    recommended.truncate(options.max_rows);
    downloaded_rows.extend(recommended);

    ModelSelection {
        rows: downloaded_rows,
        hidden_count,
        relaxed,
    }
}

fn is_better_family_pick(candidate: &ModelPick, current: &ModelPick) -> bool {
    quant_quality(&candidate.quant)
        .cmp(&quant_quality(&current.quant))
        .then_with(|| candidate.model.params_b.total_cmp(&current.model.params_b))
        .then_with(|| candidate.fit.cmp(&current.fit))
        .then_with(|| candidate.est_tok_s.total_cmp(&current.est_tok_s))
        .then_with(|| current.model_id.cmp(&candidate.model_id))
        .is_gt()
}

fn sort_rows(rows: &mut [ModelPick]) {
    rows.sort_by(|left, right| {
        right
            .fit
            .cmp(&left.fit)
            .then_with(|| right.model.params_b.total_cmp(&left.model.params_b))
            .then_with(|| right.est_tok_s.total_cmp(&left.est_tok_s))
            .then_with(|| left.model_id.cmp(&right.model_id))
    });
}

fn model_family(model: &ModelSpec) -> String {
    if !model.family.trim().is_empty() {
        return model.family.clone();
    }

    let tokens = model.id.split('-').collect::<Vec<_>>();
    let size_index = tokens.iter().position(|token| is_size_token(token));
    let family_tokens = size_index.map_or(tokens.as_slice(), |index| &tokens[..index]);
    if family_tokens.is_empty() {
        model.id.clone()
    } else {
        family_tokens.join("-")
    }
}

fn is_size_token(token: &str) -> bool {
    let Some(size) = token.strip_suffix(['b', 'B']) else {
        return false;
    };
    let mut parts = size.split('.');
    let integer = parts.next().unwrap_or_default();
    let fraction = parts.next();
    !integer.is_empty()
        && integer.chars().all(|character| character.is_ascii_digit())
        && fraction.is_none_or(|value| {
            !value.is_empty() && value.chars().all(|character| character.is_ascii_digit())
        })
}

fn quant_quality(quant: &str) -> u8 {
    match quant.to_ascii_uppercase().as_str() {
        "F32" => 100,
        "F16" | "BF16" => 95,
        "Q8_0" => 80,
        "Q6_K" => 70,
        "Q5_K_M" => 65,
        "Q5_K_S" => 60,
        "Q5_1" => 55,
        "Q5_0" => 50,
        "Q4_K_M" => 45,
        "Q4_K_S" => 40,
        "Q4_1" => 35,
        "Q4_0" => 30,
        "Q3_K_L" => 25,
        "Q3_K_M" => 20,
        "Q3_K_S" => 15,
        "Q2_K" => 10,
        _ => 0,
    }
}

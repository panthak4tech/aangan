use crate::estimate::{estimate, Fit, Tunables};
use crate::model::ModelSpec;
use aangan_types::HardwareProfile;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CtxPoint {
    pub ctx: u32,
    pub kv_bytes: u64,
    pub total_bytes: u64,
    pub fit: Fit,
    pub est_tok_s: f32,
}

pub fn context_table(model: &ModelSpec, hw: &HardwareProfile) -> Vec<CtxPoint> {
    let upper = model.context_max.clamp(1, 131_072);
    let mut contexts = Vec::new();

    if upper >= 2_048 {
        let mut ctx = 2_048_u32;
        loop {
            contexts.push(ctx);
            if ctx >= upper {
                break;
            }
            ctx = ctx.saturating_mul(2).min(upper);
        }
    }

    if model.context_max < 131_072
        && model.context_max > 0
        && !contexts.contains(&model.context_max)
        && contexts.last().copied() != Some(model.context_max)
    {
        contexts.push(model.context_max);
    }

    contexts.sort_unstable();
    contexts.dedup();

    let tunables = Tunables::default();
    contexts
        .into_iter()
        .map(|ctx| {
            let estimate = estimate(hw, model, ctx, &tunables);
            CtxPoint {
                ctx,
                kv_bytes: estimate.kv_cache_bytes,
                total_bytes: estimate.memory_required_bytes,
                fit: estimate.fit,
                est_tok_s: estimate.decode_tps as f32,
            }
        })
        .collect()
}

pub fn default_ctx(table: &[CtxPoint]) -> u32 {
    let Some(reference_fit) = table
        .iter()
        .find(|point| point.ctx == 2048)
        .map(|point| point.fit)
    else {
        return table.first().map(|point| point.ctx).unwrap_or(2048);
    };

    table
        .iter()
        .filter(|point| point.ctx <= 8192 && point.fit == reference_fit)
        .map(|point| point.ctx)
        .max()
        .unwrap_or(2048)
}

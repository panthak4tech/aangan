use aangan_types::HardwareProfile;
use fitcalc::{select_models, Fit, License, ModelPick, ModelSpec, SelectOptions};
use std::collections::HashSet;

fn cpu_16gb() -> HardwareProfile {
    let mut profile = profile(include_str!("../../../fixtures/profiles/cpu_only_8gb.json"));
    profile.memory.total_bytes = 16_000_000_000;
    profile.memory.available_bytes = 12_000_000_000;
    profile
}

fn gpu_8gb() -> HardwareProfile {
    let mut profile = profile(include_str!("../../../fixtures/profiles/rtx3060_12gb.json"));
    profile.gpus[0].dedicated_vram_bytes = 8_000_000_000;
    profile
}

fn gpu_24gb() -> HardwareProfile {
    profile(include_str!("../../../fixtures/profiles/rtx4090_24gb.json"))
}

fn profile(json: &str) -> HardwareProfile {
    serde_json::from_str(json).expect("hardware fixture parses")
}

fn model(id: &str, family: &str, params_b: f64, quant: &str, file_size_bytes: u64) -> ModelSpec {
    ModelSpec {
        id: id.into(),
        name: id.into(),
        family: family.into(),
        params_b,
        active_params_b: params_b,
        quant: quant.into(),
        file_size_bytes,
        n_layers: 24,
        n_kv_heads: 2,
        head_dim: 64,
        context_max: 8192,
        license: License {
            id: "MIT".into(),
            osi_open: true,
            url: String::new(),
        },
        tags: Vec::new(),
        verified: false,
    }
}

fn ids(rows: &[ModelPick]) -> Vec<&str> {
    rows.iter().map(|row| row.model_id.as_str()).collect()
}

#[test]
fn downloaded_models_are_first_even_when_their_fit_is_poor() {
    let catalog = vec![
        model("tiny-q4", "Tiny", 1.0, "Q4_K_M", 500_000_000),
        model("large-q4", "Large", 72.0, "Q4_K_M", 44_000_000_000),
    ];
    let downloaded = HashSet::from(["large-q4".to_string()]);

    let selection = select_models(
        &catalog,
        &cpu_16gb(),
        &downloaded,
        &SelectOptions::default(),
    );

    assert_eq!(selection.rows[0].model_id, "large-q4");
    assert!(selection.rows[0].downloaded);
    assert_eq!(selection.rows[0].fit, Fit::WontFit);
    assert_eq!(selection.rows[1].model_id, "tiny-q4");
}

#[test]
fn chooses_the_highest_quality_quant_and_one_model_per_family() {
    let catalog = vec![
        model("qwen-1b-q4", "Qwen", 1.0, "Q4_K_M", 500_000_000),
        model("qwen-1b-q8", "Qwen", 1.0, "Q8_0", 900_000_000),
        model("llama-1b-q4", "Llama", 1.0, "Q4_K_M", 500_000_000),
    ];

    let selection = select_models(
        &catalog,
        &gpu_24gb(),
        &HashSet::new(),
        &SelectOptions::default(),
    );

    assert_eq!(selection.rows.len(), 2);
    assert!(ids(&selection.rows).contains(&"qwen-1b-q8"));
    assert!(!ids(&selection.rows).contains(&"qwen-1b-q4"));
    assert_eq!(selection.hidden_count, 1);
}

#[test]
fn falls_back_to_model_id_prefix_when_family_is_missing() {
    let mut item = model(
        "sample-model-1.5b-instruct-q4_k_m",
        "",
        1.0,
        "Q4_K_M",
        500_000_000,
    );
    item.family = "  ".into();

    let selection = select_models(
        &[item],
        &gpu_24gb(),
        &HashSet::new(),
        &SelectOptions::default(),
    );

    assert_eq!(selection.rows[0].family, "sample-model");
}

#[test]
fn sorts_by_fit_then_parameter_count_then_estimated_speed() {
    let catalog = vec![
        model("family-large", "Large", 7.0, "Q4_K_M", 3_500_000_000),
        model("family-small", "Small", 1.0, "Q4_K_M", 500_000_000),
        model("family-medium", "Medium", 3.0, "Q4_K_M", 1_500_000_000),
    ];

    let selection = select_models(
        &catalog,
        &gpu_8gb(),
        &HashSet::new(),
        &SelectOptions {
            show_all: true,
            ..SelectOptions::default()
        },
    );

    assert!(selection.rows.windows(2).all(|pair| {
        pair[0].fit > pair[1].fit
            || (pair[0].fit == pair[1].fit
                && (pair[0].model.params_b > pair[1].model.params_b
                    || (pair[0].model.params_b == pair[1].model.params_b
                        && pair[0].est_tok_s >= pair[1].est_tok_s)))
    }));
    assert_eq!(selection.rows.len(), catalog.len());
    assert_eq!(selection.hidden_count, 0);
}

#[test]
fn caps_non_downloaded_rows_and_counts_every_hidden_model() {
    let catalog = (0..8)
        .map(|index| {
            model(
                &format!("family-{index}"),
                &format!("Family {index}"),
                1.0,
                "Q4_K_M",
                500_000_000,
            )
        })
        .collect::<Vec<_>>();
    let downloaded = HashSet::from(["family-7".to_string()]);

    let selection = select_models(
        &catalog,
        &gpu_24gb(),
        &downloaded,
        &SelectOptions {
            max_rows: 2,
            ..SelectOptions::default()
        },
    );

    assert_eq!(selection.rows.len(), 3);
    assert_eq!(selection.rows[0].model_id, "family-7");
    assert_eq!(selection.hidden_count, 5);
}

#[test]
fn relaxes_from_good_to_slow_when_no_model_reaches_good() {
    let catalog = vec![model("slow-1b", "Slow", 1.0, "Q4_K_M", 500_000_000)];
    let mut hardware = cpu_16gb();
    hardware.memory.read_bandwidth_gbps = Some(5.5);

    let selection = select_models(
        &catalog,
        &hardware,
        &HashSet::new(),
        &SelectOptions::default(),
    );

    assert!(selection.relaxed);
    assert_eq!(selection.rows.len(), 1);
    assert_eq!(selection.rows[0].fit, Fit::Slow);
}

#[test]
fn show_all_keeps_every_family_variant_after_downloaded_models() {
    let catalog = vec![
        model("qwen-q4", "Qwen", 1.0, "Q4_K_M", 500_000_000),
        model("qwen-q8", "Qwen", 1.0, "Q8_0", 900_000_000),
        model("llama-q4", "Llama", 1.0, "Q4_K_M", 500_000_000),
    ];
    let downloaded = HashSet::from(["llama-q4".to_string()]);

    let selection = select_models(
        &catalog,
        &gpu_24gb(),
        &downloaded,
        &SelectOptions {
            show_all: true,
            ..SelectOptions::default()
        },
    );

    assert_eq!(selection.rows[0].model_id, "llama-q4");
    assert_eq!(selection.rows.len(), catalog.len());
    assert_eq!(selection.hidden_count, 0);
    assert!(!selection.relaxed);
}

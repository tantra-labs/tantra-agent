use std::collections::{BTreeMap, BTreeSet};
use tantra_agent_core::prompt::{
    prompt_by_name, render_prompt, specialist_by_id, specialist_specs,
};

const KNOWN: &[&str] = &[
    "tantra_search_tools",
    "tantra_describe_tool",
    "tantra_read_result",
    "tantra_library_search",
    "publish_research_dossier",
    "portfolio_view",
    "positions_view",
    "pnl_view",
    "taxlots_view",
    "risk_inspect",
    "market_quote",
    "market_history",
    "fundamental_ratios",
    "screener_scan",
    "regime_check",
    "tantra_portfolio_optimize",
    "tantra_multi_period_optimize",
    "run_backtest",
    "get_backtest_run",
    "tantra_walk_forward",
    "tantra_monte_carlo",
    "tantra_price_derivatives",
    "research_calc",
    "options_chain",
    "oi_buildup",
    "strategy_loop_eval",
    "fund_search",
    "fund_holdings",
];

#[test]
fn four_unique_specs() {
    let specs = specialist_specs();
    assert_eq!(specs.len(), 4);
    let ids: BTreeSet<_> = specs.iter().map(|s| s.id.clone()).collect();
    assert_eq!(ids.len(), 4);
    let names: BTreeSet<_> = specs
        .iter()
        .filter_map(|s| s.prompt.as_ref().map(|p| p.name.clone()))
        .collect();
    assert_eq!(names.len(), 4);
    assert_eq!(specs[0].id, "portfolio_auditor");
    assert_eq!(specs[3].id, "sip_swing_planner");
}

#[test]
fn specs_are_well_formed() {
    for s in specialist_specs() {
        for t in [
            "publish_research_dossier",
            "tantra_search_tools",
            "tantra_describe_tool",
            "tantra_read_result",
        ] {
            assert!(s.tools.iter().any(|x| x == t), "{} missing {t}", s.id);
        }
        assert!(s.system_prompt.contains("publish_research_dossier"));
        assert!(s.system_prompt.contains("unavailable_capabilities"));
        for t in &s.tools {
            assert!(KNOWN.contains(&t.as_str()), "{}: unknown tool {t}", s.id);
        }
        assert_eq!(s.output.schema_id, "tantra_research::ResearchDossier");
        assert!(s.model.is_none());
    }
}

#[test]
fn render_prompt_behaviour() {
    let (_, p) = prompt_by_name("invest_lumpsum").expect("prompt");
    let mut args = BTreeMap::new();
    args.insert("capital".to_string(), "100000".to_string());
    let out = render_prompt(&p, &args).expect("render");
    assert!(out.contains("100000"));
    assert!(out.contains("(not specified)"));
    assert!(!out.contains("{{"));
    let err = render_prompt(&p, &BTreeMap::new()).expect_err("missing");
    assert!(err.contains("capital"));
}

#[test]
fn allows_prefix_variants() {
    let s = specialist_by_id("capital_allocator").expect("spec");
    assert!(s.allows("portfolio_optimize"));
    assert!(s.allows("tantra_portfolio_optimize"));
    assert!(s.allows("run_backtest"));
    assert!(!s.allows("propose_trade"));
}

#[test]
fn every_prompt_renders_fully_with_all_args() {
    for spec in specialist_specs() {
        let p = spec.prompt.clone().expect("every specialist has a prompt");
        let args: BTreeMap<String, String> = p
            .arguments
            .iter()
            .map(|a| (a.name.clone(), format!("v_{}", a.name)))
            .collect();
        let out = render_prompt(&p, &args).expect("render");
        assert!(!out.contains("{{"), "{} left a placeholder: {out}", p.name);
        for a in &p.arguments {
            assert!(
                out.contains(&format!("v_{}", a.name)),
                "{} dropped {}",
                p.name,
                a.name
            );
        }
    }
}

#[test]
fn argument_values_are_not_re_expanded() {
    let (_, p) = prompt_by_name("invest_lumpsum").expect("prompt");
    let mut args = BTreeMap::new();
    args.insert("capital".to_string(), "{{horizon}}".to_string());
    args.insert("horizon".to_string(), "INJECTED".to_string());
    let out = render_prompt(&p, &args).expect("render");
    assert!(out.contains("{{horizon}}"));
}

#[test]
fn protocol_forbids_orders_and_prose_math() {
    for spec in specialist_specs() {
        let sp = &spec.system_prompt;
        assert!(sp.contains("never call `propose_trade`"), "{}", spec.id);
        assert!(!sp.contains("HHI = sum"), "{} asks for prose math", spec.id);
        assert!(
            !spec.tools.iter().any(|t| t == "propose_trade"),
            "{}",
            spec.id
        );
        assert!(
            spec.tools.iter().any(|t| t == "risk_inspect"),
            "{}",
            spec.id
        );
    }
}

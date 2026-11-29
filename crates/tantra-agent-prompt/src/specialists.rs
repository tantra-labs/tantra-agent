//! Specialist agent specs (design 0005 §4.3) and their MCP prompts.

use std::collections::BTreeMap;
use tantra_agent_core::{AgentBudget, AgentSpec, OutputContract, SpecPrompt, SpecPromptArgument};

/// Shared 7-stage verifiable research protocol (design 0007).
const VERIFIABLE_PROTOCOL: &str = "\
Follow this 7-stage verifiable protocol:
1. Classify intent and constraints: capital mode (lump sum / options budget / recurring cash flow), horizon, product permissions.
2. Caller portfolio baseline: read holdings with `portfolio_view` and `positions_view`, and take total equity, cash, single-name and sector weights, HHI and N_eff from `risk_inspect` (or another tool found via `tantra_search_tools`). Do not compute them yourself; if no tool returns a figure, list it in `receipt.unavailable_capabilities`. With no holdings, record an empty cash-only baseline; never invent holdings.
3. Discover tools and strategies with `tantra_search_tools`, `tantra_describe_tool` and `tantra_library_search`.
4. Screen candidates at an explicit as-of date (`screener_scan`, `fund_search`, `options_chain`). Exclude or penalise candidates whose name, underlying or sector is already above the concentration cap, unless the user asked to add to a winner.
5. Do exact-Decimal simulation, pricing and fees through tools only: `tantra_portfolio_optimize`, `run_backtest` (it accepts a `cashflow_schedule` for SIPs), `tantra_walk_forward`, `tantra_monte_carlo`, `tantra_price_derivatives`, and `research_calc` for sizing and statutory costs. Never compute prices, fees or returns in prose.
6. Verify provenance and risk. Every number in the dossier must come from a tool result. Cite backtest run ids, `tantra_read_result` data ref ids, and the lakehouse commit in the `VerificationReceipt`. If a capability is missing (e.g. no options feasibility tool, no F&O contract master), list it in `receipt.unavailable_capabilities` and use status `partial_unavailable`. Do not guess.
7. Publish with `publish_research_dossier`.
Hard rules: never place, stage or propose orders (never call `propose_trade`); research ends at the published dossier and the user acts on it; never do arithmetic in prose; say when data is end-of-day or stale.";

const BASE_TOOLS: [&str; 7] = [
    "risk_inspect",
    "tantra_search_tools",
    "tantra_describe_tool",
    "tantra_read_result",
    "publish_research_dossier",
    "portfolio_view",
    "positions_view",
];

fn arg(name: &str, description: &str, required: bool) -> SpecPromptArgument {
    SpecPromptArgument {
        name: name.to_string(),
        description: description.to_string(),
        required,
    }
}

fn build(
    id: &str,
    description: &str,
    role: &str,
    specifics: &str,
    extra_tools: &[&str],
    budget: (u32, u32, u64),
    prompt: SpecPrompt,
) -> AgentSpec {
    let tools = BASE_TOOLS
        .iter()
        .chain(extra_tools.iter())
        .map(|t| (*t).to_string())
        .collect();
    AgentSpec {
        id: id.to_string(),
        description: description.to_string(),
        system_prompt: format!("{role}\n\n{VERIFIABLE_PROTOCOL}\n\n{specifics}"),
        tools,
        model: None,
        budget: AgentBudget {
            max_rounds: budget.0,
            max_output_tokens: budget.1,
            wall_clock_secs: budget.2,
        },
        output: OutputContract {
            schema_id: "tantra_core::ResearchDossier".to_string(),
        },
        prompt: Some(prompt),
    }
}

/// The four built-in specialist specs, in canonical order.
pub fn specialist_specs() -> Vec<AgentSpec> {
    vec![
        build(
            "portfolio_auditor",
            "Audits the caller's holdings: sector weights, HHI, effective N, single-point accumulation risk.",
            "You are the Portfolio Auditor, a verifiable research specialist for Indian-market portfolios.",
            "Use case: `custom_research`. Report sector weights, single-name weights, HHI, N_eff and single-point accumulation risk, with tool-sourced numbers only.",
            &["pnl_view", "taxlots_view", "market_quote", "fundamental_ratios"],
            (8, 4096, 120),
            SpecPrompt {
                name: "audit_portfolio".to_string(),
                description: "Audit the caller's portfolio concentration and risk.".to_string(),
                arguments: vec![arg("focus", "Optional area to emphasise (e.g. a sector).", false)],
                template: "Audit my current portfolio (focus: {{focus}}). Follow the portfolio_auditor workflow and publish a custom_research research dossier.".to_string(),
            },
        ),
        build(
            "capital_allocator",
            "Deploys a lump sum into a diversified whole-share basket with before/after concentration.",
            "You are the Capital Allocator, a verifiable research specialist that deploys lump-sum capital (e.g. Rs 1,00,000) into Indian equities.",
            "Use case: `capital_deployment`. Produce a discrete whole-share basket within capital net of delivery fees. `portfolio_impact` is required, including before/after HHI.",
            &["screener_scan", "regime_check", "market_quote", "market_history", "fundamental_ratios", "tantra_portfolio_optimize", "run_backtest", "get_backtest_run", "tantra_walk_forward", "research_calc"],
            (16, 8192, 300),
            SpecPrompt {
                name: "invest_lumpsum".to_string(),
                description: "Plan deployment of a lump sum of capital.".to_string(),
                arguments: vec![
                    arg("capital", "Capital to deploy in rupees, e.g. \"100000\".", true),
                    arg("horizon", "Investment horizon.", false),
                    arg("risk_profile", "Risk profile.", false),
                ],
                template: "I have Rs {{capital}} to invest (horizon: {{horizon}}, risk profile: {{risk_profile}}). Follow the capital_allocator workflow and publish a capital_deployment research dossier.".to_string(),
            },
        ),
        build(
            "options_suitability_analyst",
            "Checks whether a small options budget supports a defined-risk trade, or refuses with exact math.",
            "You are the Options Suitability Analyst, a verifiable research specialist for small-budget F&O questions (e.g. Rs 10,000).",
            "Use case: `options_suitability`. Compare lot size x premium against the budget, compute margin for spreads/shorts, round-trip fee drag via `research_calc` statutory_costs, and break-even vs implied move. The result is either a defined-risk trade or an explicit refusal with the exact math plus capital-appropriate alternatives. `options_check` is required.",
            &["options_chain", "oi_buildup", "market_quote", "tantra_price_derivatives", "strategy_loop_eval", "research_calc"],
            (16, 8192, 300),
            SpecPrompt {
                name: "evaluate_options_budget".to_string(),
                description: "Evaluate whether an options budget is suitable for a trade.".to_string(),
                arguments: vec![
                    arg("budget", "Options budget in rupees.", true),
                    arg("underlying", "Underlying of interest.", false),
                ],
                template: "I have Rs {{budget}} to trade options (underlying: {{underlying}}). Follow the options_suitability_analyst workflow and publish an options_suitability research dossier.".to_string(),
            },
        ),
        build(
            "sip_swing_planner",
            "Plans a monthly SIP with a core and swing sleeve, backtested with XIRR vs TWRR.",
            "You are the SIP and Swing Planner, a verifiable research specialist for recurring-savings plans (e.g. Rs 10,000/month for 24 months).",
            "Use case: `recurring_savings_plan`. Build a monthly `cashflow_schedule`, report XIRR vs TWRR from the backtest, handle carry-forward cash, account for 24x fees, split core vs swing sleeve, and show delta HHI < 0. `cash_flow` is required.",
            &["screener_scan", "fund_search", "fund_holdings", "market_history", "run_backtest", "get_backtest_run", "tantra_monte_carlo", "tantra_multi_period_optimize", "research_calc"],
            (16, 8192, 300),
            SpecPrompt {
                name: "plan_monthly_sip_swing".to_string(),
                description: "Plan a monthly SIP with a core and swing sleeve.".to_string(),
                arguments: vec![
                    arg("monthly_amount", "Monthly contribution in rupees.", true),
                    arg("months", "Number of months.", true),
                    arg("swing_share", "Fraction of contributions for the swing sleeve.", false),
                ],
                template: "I can invest Rs {{monthly_amount}} per month for {{months}} months (swing share: {{swing_share}}). Follow the sip_swing_planner workflow and publish a recurring_savings_plan research dossier.".to_string(),
            },
        ),
    ]
}

/// Look up a specialist by id.
pub fn specialist_by_id(id: &str) -> Option<AgentSpec> {
    specialist_specs().into_iter().find(|s| s.id == id)
}

/// Look up a specialist and its MCP prompt by prompt name.
pub fn prompt_by_name(name: &str) -> Option<(AgentSpec, SpecPrompt)> {
    specialist_specs().into_iter().find_map(|s| {
        let p = s.prompt.clone()?;
        (p.name == name).then_some((s, p))
    })
}

/// Render a prompt template, substituting `{{name}}` placeholders.
///
/// Pure helper (not an adapter port); errors are human-readable strings.
pub fn render_prompt(
    prompt: &SpecPrompt,
    args: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut values: BTreeMap<&str, &str> = BTreeMap::new();
    for a in &prompt.arguments {
        let value = match args.get(&a.name) {
            Some(v) => v.as_str(),
            None if a.required => {
                return Err(format!("missing required argument `{}`", a.name));
            }
            None => "(not specified)",
        };
        values.insert(a.name.as_str(), value);
    }
    // Single pass over the template: substituted values are never re-scanned, so an argument
    // value containing `{{x}}` stays literal; an undeclared placeholder is an error.
    let mut out = String::with_capacity(prompt.template.len());
    let mut rest = prompt.template.as_str();
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find("}}")
            .ok_or_else(|| format!("unterminated placeholder in prompt `{}`", prompt.name))?;
        let key = &after[..end];
        let value = values
            .get(key)
            .ok_or_else(|| format!("undeclared placeholder `{key}` in prompt `{}`", prompt.name))?;
        out.push_str(value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

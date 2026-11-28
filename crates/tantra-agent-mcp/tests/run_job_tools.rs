//! `run_backtest` / `get_backtest_run` / `optimize_strategy` / `get_sweep_job` against a fake
//! runtime port: typed forwarding, untrusted pass-through, and closed-schema negatives.

use std::sync::{Arc, Mutex};

use rust_decimal::Decimal;
use serde_json::{Value, json};
use tantra_agent_core::run_jobs::{BacktestJobRequest, RunJobPort, SweepJobRequest};
use tantra_agent_core::strategy_loop::StrategyLoopPortError;
use tantra_agent_mcp::tools::list_tool_definitions;
use tantra_agent_mcp::{McpError, McpServer};

#[derive(Default)]
struct Fake {
    backtest: Mutex<Option<BacktestJobRequest>>,
    sweep: Mutex<Option<SweepJobRequest>>,
    ids: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl RunJobPort for Fake {
    async fn submit_backtest(
        &self,
        req: BacktestJobRequest,
    ) -> Result<Value, StrategyLoopPortError> {
        *self.backtest.lock().unwrap() = Some(req);
        Ok(json!({"run_id": "bt_1", "status": "pending"}))
    }
    async fn backtest_status(&self, run_id: &str) -> Result<Value, StrategyLoopPortError> {
        self.ids.lock().unwrap().push(run_id.to_string());
        Ok(json!({"run_id": run_id, "status": "completed"}))
    }
    async fn submit_sweep(&self, req: SweepJobRequest) -> Result<Value, StrategyLoopPortError> {
        *self.sweep.lock().unwrap() = Some(req);
        Ok(json!({"job_id": "sw_1", "status": "pending"}))
    }
    async fn sweep_status(&self, job_id: &str) -> Result<Value, StrategyLoopPortError> {
        self.ids.lock().unwrap().push(job_id.to_string());
        Ok(json!({"job_id": job_id, "status": "running"}))
    }
}

fn server() -> (McpServer, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    (McpServer::new().with_run_job_port(fake.clone()), fake)
}

fn bt_args() -> Value {
    json!({
        "strategy": "S", "universe": "nifty50", "start": "2024-01-01", "end": "2024-06-30",
        "initial_capital": "2500000", "seed": 7
    })
}

fn sweep_args() -> Value {
    json!({"strategy": "S", "params": {"p": [1, 10, 1]}, "trials": 5, "seed": 3})
}

fn data_of(v: &Value) -> Value {
    v["data"].clone()
}

#[tokio::test]
async fn run_backtest_forwards_typed_request_and_passes_data_through() {
    let (s, fake) = server();
    let out = s.call_tool("run_backtest", bt_args()).await.unwrap();
    assert_eq!(
        data_of(&out),
        json!({"run_id": "bt_1", "status": "pending"})
    );
    let req = fake.backtest.lock().unwrap().clone().unwrap();
    assert_eq!(req.initial_capital, Some(Decimal::from(2_500_000)));
    assert_eq!(req.seed, 7);
}

#[tokio::test]
async fn get_backtest_run_passes_id() {
    let (s, fake) = server();
    let out = s
        .call_tool("get_backtest_run", json!({"run_id": "bt_1"}))
        .await
        .unwrap();
    assert_eq!(data_of(&out)["status"], "completed");
    assert_eq!(fake.ids.lock().unwrap().as_slice(), ["bt_1"]);
}

#[tokio::test]
async fn optimize_strategy_forwards_sweep() {
    let (s, fake) = server();
    let out = s
        .call_tool("optimize_strategy", sweep_args())
        .await
        .unwrap();
    assert_eq!(
        data_of(&out),
        json!({"job_id": "sw_1", "status": "pending"})
    );
    let req = fake.sweep.lock().unwrap().clone().unwrap();
    assert_eq!((req.trials, req.seed), (5, 3));
    assert!(req.params.contains_key("p"));
}

#[tokio::test]
async fn get_sweep_job_passes_id() {
    let (s, _) = server();
    let out = s
        .call_tool("get_sweep_job", json!({"job_id": "sw_1"}))
        .await
        .unwrap();
    assert_eq!(data_of(&out)["status"], "running");
}

fn assert_invalid(r: Result<Value, McpError>) {
    assert!(matches!(r, Err(McpError::InvalidArguments(_))), "{r:?}");
}

#[tokio::test]
async fn negatives_are_invalid_arguments() {
    let (s, fake) = server();
    let mut a = bt_args();
    a["initial_capital"] = json!(2500000);
    assert_invalid(s.call_tool("run_backtest", a).await);
    let mut a = bt_args();
    a["extra"] = json!(1);
    assert_invalid(s.call_tool("run_backtest", a).await);
    let mut a = bt_args();
    a["seed"] = json!(0);
    assert_invalid(s.call_tool("run_backtest", a).await);
    for t in [0, 513] {
        let mut a = sweep_args();
        a["trials"] = json!(t);
        assert_invalid(s.call_tool("optimize_strategy", a).await);
    }
    assert_invalid(
        s.call_tool("get_backtest_run", json!({"run_id": "../x"}))
            .await,
    );
    assert_invalid(s.call_tool("get_sweep_job", json!({"job_id": "a/b"})).await);
    assert!(fake.backtest.lock().unwrap().is_none());
    assert!(fake.sweep.lock().unwrap().is_none());
}

#[test]
fn run_job_tool_schemas_are_closed() {
    let defs = list_tool_definitions();
    for name in [
        "run_backtest",
        "get_backtest_run",
        "optimize_strategy",
        "get_sweep_job",
    ] {
        let d = defs.iter().find(|d| d["name"] == name).expect(name);
        assert_eq!(
            d["inputSchema"]["additionalProperties"],
            json!(false),
            "{name}"
        );
    }
}

//! Integration and Golden Conformance tests for tantra-agent-mcp.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use rust_decimal::Decimal;
use serde_json::json;
use tantra_agent_core::quant_ports::{
    AllocationEnginePort, AllocationProblem, MultiPeriodConfig, MultiPeriodPlan, MultiPeriodStep,
    OptionGreeks, OptionPricingParams, OptionPricingPort, QuantPortError,
};
use tantra_agent_mcp::frontier::ManifestGenerator;
use tantra_agent_mcp::server::{McpServer, RpcMessage};
use tantra_agent_mcp::tools::list_tool_definitions;
use tantra_agent_mcp::transport::{create_router, run_stdio_transport};
use tantra_core::InstrumentId;

#[tokio::test]
async fn test_mcp_initialize() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(1),
        method: "initialize".to_string(),
        params: json!({}),
    };

    let resp = server
        .handle_message(&msg)
        .await
        .expect("expected response");
    if let RpcMessage::Response { id, result, error } = resp {
        assert_eq!(id, json!(1));
        assert!(error.is_none());
        let res = result.expect("result should exist");
        assert_eq!(res["protocolVersion"], "2024-11-05");
        assert_eq!(res["serverInfo"]["name"], "tantra-agent");
        assert!(res["capabilities"]["tools"].is_object());
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_mcp_tools_list() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!("req-2"),
        method: "tools/list".to_string(),
        params: json!({}),
    };

    let resp = server
        .handle_message(&msg)
        .await
        .expect("expected response");
    if let RpcMessage::Response { id, result, error } = resp {
        assert_eq!(id, json!("req-2"));
        assert!(error.is_none());
        let res = result.expect("result should exist");
        let tools = res["tools"].as_array().expect("tools array");
        assert!(tools.len() >= 6);

        let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();

        assert!(tool_names.contains(&"get_indicator_catalog"));
        assert!(tool_names.contains(&"check_spec"));
        assert!(tool_names.contains(&"run_backtest"));
        assert!(tool_names.contains(&"evaluate_metrics"));
        assert!(tool_names.contains(&"optimize_strategy"));
        assert!(tool_names.contains(&"explain_decision"));
        assert!(tool_names.contains(&"get_backtest_run"));
        assert!(tool_names.contains(&"get_sweep_job"));
        assert!(tool_names.contains(&"tantra_forecast_series"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_tool_get_indicator_catalog() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(3),
        method: "tools/call".to_string(),
        params: json!({
            "name": "get_indicator_catalog",
            "arguments": {}
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        let data = &structured["data"];
        let indicators = data["indicators"].as_array().expect("indicators array");
        assert!(indicators.len() >= 10);

        let names: Vec<&str> = indicators
            .iter()
            .filter_map(|i| i["name"].as_str())
            .collect();

        // Verify catalog contains core verified indicators
        assert!(names.contains(&"SMA"));
        assert!(names.contains(&"EMA"));
        assert!(names.contains(&"RSI"));
        assert!(names.contains(&"MACD"));
        assert!(names.contains(&"CPR"));
        assert!(names.contains(&"VWAP"));
        assert!(names.contains(&"ATR"));
        assert!(names.contains(&"SUPERTREND"));
        assert!(names.contains(&"BOLLINGER_BANDS"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_tool_check_spec_valid_and_invalid() {
    let server = McpServer::new();

    // 1. Valid specification
    let valid_spec = json!({
        "name": "TEST_MOMENTUM_ALGO",
        "driving_timeframe": { "aggregation": "minute", "interval": 5 },
        "warmup_bars": 50,
        "indicators": [
            {
                "name": "RSI",
                "params": { "length": 14.0 }
            },
            {
                "name": "SMA",
                "params": { "length": 50.0 }
            }
        ]
    });

    let msg = RpcMessage::Request {
        id: json!(4),
        method: "tools/call".to_string(),
        params: json!({
            "name": "check_spec",
            "arguments": {
                "strategy_manifest": valid_spec
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        let data = &structured["data"];
        assert_eq!(data["status"], "valid");
    } else {
        panic!("unexpected response type");
    }

    // 2. Invalid specification with unapproved hallucinated indicator
    let invalid_spec = json!({
        "name": "HALLUCINATED_ALGO",
        "indicators": [
            {
                "name": "SECRET_QUANTUM_ORACLE",
                "params": { "alpha": 99.0 }
            }
        ]
    });

    let msg_invalid = RpcMessage::Request {
        id: json!(5),
        method: "tools/call".to_string(),
        params: json!({
            "name": "check_spec",
            "arguments": {
                "strategy_manifest": invalid_spec
            }
        }),
    };

    let resp_invalid = server.handle_message(&msg_invalid).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp_invalid {
        assert!(error.is_some());
        let err = error.unwrap();
        assert!(
            err.message.contains("SECRET_QUANTUM_ORACLE") || err.message.contains("validation")
        );
    } else {
        panic!("expected validation error");
    }
}

async fn assert_unwired_not_configured(name: &str, arguments: serde_json::Value) {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(6),
        method: "tools/call".to_string(),
        params: json!({ "name": name, "arguments": arguments }),
    };
    let resp = server.handle_message(&msg).await.expect("response");
    match resp {
        RpcMessage::Response {
            error: Some(e),
            result: None,
            ..
        } => assert!(e.message.contains("not configured"), "{}", e.message),
        other => panic!("expected error response, got {other:?}"),
    }
}

#[tokio::test]
async fn test_tool_run_backtest_unwired_errors() {
    assert_unwired_not_configured(
        "run_backtest",
        json!({
            "strategy": "NIFTY_TREND_V1",
            "universe": "nifty50",
            "start": "2024-01-01",
            "end": "2024-06-30",
            "initial_capital": "2500000",
            "seed": 1337
        }),
    )
    .await;
}

#[tokio::test]
async fn test_tool_evaluate_metrics() {
    let server = McpServer::new();

    let trade_log = json!([
        { "timestamp": "2026-01-01T09:15:00Z", "instrument": "RELIANCE.NSE", "side": "BUY", "quantity": "100", "price": "2500.0", "pnl": "1500.0" },
        { "timestamp": "2026-01-02T09:15:00Z", "instrument": "RELIANCE.NSE", "side": "SELL", "quantity": "100", "price": "2515.0", "pnl": "-500.0" },
        { "timestamp": "2026-01-03T09:15:00Z", "instrument": "TCS.NSE", "side": "BUY", "quantity": "50", "price": "3800.0", "pnl": "2200.0" },
        { "timestamp": "2026-01-04T09:15:00Z", "instrument": "INFY.NSE", "side": "BUY", "quantity": "75", "price": "1800.0", "pnl": "800.0" }
    ]);

    let msg = RpcMessage::Request {
        id: json!(7),
        method: "tools/call".to_string(),
        params: json!({
            "name": "evaluate_metrics",
            "arguments": {
                "trade_log": trade_log,
                "config": {
                    "risk_free_rate": "0.06",
                    "periods_per_year": 252,
                    "num_trials": 5,
                    "orders_count": 8,
                    "fills_count": 4
                }
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none(), "{error:?}");
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        let data = &structured["data"];
        assert_eq!(data["total_trades"], 4);
        assert_eq!(data["win_rate"], "75");
        assert_eq!(data["otr"], "2");
        assert!(data.get("pbo").is_none());
        assert!(
            data["sharpe"]
                .as_str()
                .and_then(|s| s.parse::<Decimal>().ok())
                .is_some()
        );
        assert!(
            data["sortino"]
                .as_str()
                .and_then(|s| s.parse::<Decimal>().ok())
                .is_some()
        );
        assert!(
            data["max_drawdown"]
                .as_str()
                .and_then(|s| s.parse::<Decimal>().ok())
                .is_some()
        );
        assert!(
            data["dsr"]
                .as_str()
                .and_then(|s| s.parse::<Decimal>().ok())
                .is_some()
        );
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_tool_optimize_strategy_unwired_errors() {
    assert_unwired_not_configured(
        "optimize_strategy",
        json!({
            "strategy": "CPR_BREAKOUT",
            "params": { "period": [5, 50, 5] },
            "trials": 50,
            "seed": 99
        }),
    )
    .await;
}

#[tokio::test]
async fn test_tool_explain_decision() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(9),
        method: "tools/call".to_string(),
        params: json!({
            "name": "explain_decision",
            "arguments": { "record_hash": "a".repeat(64) }
        }),
    };
    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response {
        error: Some(e),
        result: None,
        ..
    } = resp
    {
        assert!(e.message.contains("not configured"), "{}", e.message);
    } else {
        panic!("expected error response");
    }
}

#[tokio::test]
async fn test_tool_forecast_series() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(10),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_forecast_series",
            "arguments": {
                "series": [100.0, 101.2, 100.7, 102.4, 103.1, 104.0],
                "horizon": 3,
                "model": "theta"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");
        assert_eq!(structured["data"]["model"]["kind"], "theta");
        assert_eq!(structured["data"]["horizon"], 3);
        assert_eq!(structured["data"]["point"]["steps"], json!([1, 2, 3]));
        assert_eq!(
            structured["data"]["point"]["values"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let interval = &structured["data"]["interval"];
        assert_eq!(interval["lower"].as_array().unwrap().len(), 3);
        assert_eq!(interval["upper"].as_array().unwrap().len(), 3);
        let blocks = structured["blocks"].as_array().unwrap();
        assert!(blocks.iter().any(|b| b["type"] == "metric_grid"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_tool_forecast_series_rejects_bad_model() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(11),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_forecast_series",
            "arguments": {
                "series": [1.0, 2.0, 3.0],
                "model": "black_magic"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp {
        assert!(error.is_some(), "unknown model must error");
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_stdio_transport() {
    let server = Arc::new(McpServer::new());

    let input_lines = format!(
        "{}\n{}\n",
        serde_json::to_string(&json!({
            "id": 101,
            "method": "initialize",
            "params": {}
        }))
        .unwrap(),
        serde_json::to_string(&json!({
            "id": 102,
            "method": "ping",
            "params": {}
        }))
        .unwrap(),
    );

    let reader = std::io::Cursor::new(input_lines.into_bytes());
    let mut writer = Vec::new();

    run_stdio_transport(server, reader, &mut writer)
        .await
        .expect("stdio transport execution");

    let output_str = String::from_utf8(writer).expect("valid utf8");
    let lines: Vec<&str> = output_str.trim().split('\n').collect();
    assert_eq!(lines.len(), 2);

    let resp1: serde_json::Value = serde_json::from_str(lines[0]).expect("json 1");
    assert_eq!(resp1["id"], 101);
    assert_eq!(resp1["result"]["serverInfo"]["name"], "tantra-agent");

    let resp2: serde_json::Value = serde_json::from_str(lines[1]).expect("json 2");
    assert_eq!(resp2["id"], 102);
}

#[tokio::test]
async fn test_sse_and_http_transport() {
    let server = Arc::new(McpServer::new());
    let router = create_router(server);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let addr = listener.local_addr().unwrap();

    let server_handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let client = reqwest::Client::new();

    // 1. Test /health
    let health_resp = client
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .expect("health request");
    assert_eq!(health_resp.status(), reqwest::StatusCode::OK);

    // 2. Test /rpc JSON-RPC call
    let rpc_resp = client
        .post(format!("http://{addr}/rpc"))
        .json(&json!({
            "id": "http-1",
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .expect("rpc request");

    assert_eq!(rpc_resp.status(), reqwest::StatusCode::OK);
    let rpc_body: serde_json::Value = rpc_resp.json().await.expect("json body");
    assert_eq!(rpc_body["id"], "http-1");
    let tools = rpc_body["result"]["tools"].as_array().expect("tools array");
    assert!(tools.len() >= 6);

    // 3. Test /sse endpoint returns endpoint event
    let sse_resp = client
        .get(format!("http://{addr}/sse"))
        .send()
        .await
        .expect("sse request");
    assert_eq!(sse_resp.status(), reqwest::StatusCode::OK);
    let content_type = sse_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(content_type.contains("text/event-stream"));

    server_handle.abort();
}

#[tokio::test]
async fn test_frontier_manifest_generation() {
    let tmp_dir = std::env::temp_dir().join(format!("mcp_manifests_{}", uuid::Uuid::new_v4()));
    let paths = ManifestGenerator::write_all(
        &tmp_dir,
        "/usr/local/bin/tantra-agent-mcp",
        &["--transport", "stdio"],
        Some("http://127.0.0.1:8000/sse"),
    )
    .expect("write manifests");

    assert!(paths.claude_desktop_path.exists());
    assert!(paths.cursor_path.exists());
    assert!(paths.gemini_path.exists());

    // Verify Claude Desktop format
    let claude_str = fs::read_to_string(&paths.claude_desktop_path).unwrap();
    let claude_val: serde_json::Value = serde_json::from_str(&claude_str).unwrap();
    assert_eq!(
        claude_val["mcpServers"]["tantra-agent"]["command"],
        "/usr/local/bin/tantra-agent-mcp"
    );

    // Verify Cursor format
    let cursor_str = fs::read_to_string(&paths.cursor_path).unwrap();
    let cursor_val: serde_json::Value = serde_json::from_str(&cursor_str).unwrap();
    assert_eq!(
        cursor_val["mcpServers"]["tantra-agent"]["url"],
        "http://127.0.0.1:8000/sse"
    );

    // Verify Gemini CLI format
    let gemini_str = fs::read_to_string(&paths.gemini_path).unwrap();
    let gemini_val: serde_json::Value = serde_json::from_str(&gemini_str).unwrap();
    assert_eq!(
        gemini_val["mcp_servers"]["tantra-agent"]["command"],
        "/usr/local/bin/tantra-agent-mcp"
    );

    let _ = fs::remove_dir_all(tmp_dir);
}

#[test]
fn test_golden_mcp_tools_schema_conformance() {
    // Verify all quantitative tool definitions in tantra-agent-mcp conform to MCP tool schema
    let quantitative_tools = list_tool_definitions();
    assert!(quantitative_tools.len() >= 6);

    for tool in &quantitative_tools {
        let name = tool["name"].as_str().expect("name");
        let desc = tool["description"].as_str().expect("description");
        assert!(!name.is_empty());
        assert!(!desc.is_empty());
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
}

// ---------------------------------------------------------------------------
// Gateway Discovery Protocol tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_gateway_search_tools() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(100),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_search_tools",
            "arguments": {
                "query": "backtest",
                "category": "all"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none(), "expected no error, got: {:?}", error);
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");
        let data = &structured["data"];
        assert_eq!(data["query"], "backtest");
        assert_eq!(data["category"], "all");
        assert!(data["count"].as_u64().unwrap() >= 1);
        let tools = data["tools"].as_array().expect("tools array");
        assert!(
            tools
                .iter()
                .any(|t| t["name"].as_str().unwrap().contains("backtest"))
        );
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_search_tools_filters_by_category() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(101),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_search_tools",
            "arguments": {
                "query": "forecast",
                "category": "forecast"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let data = &res["structuredContent"]["data"];
        assert_eq!(data["category"], "forecast");
        let tools = data["tools"].as_array().expect("tools array");
        assert!(
            tools
                .iter()
                .any(|t| t["category"].as_str() == Some("forecast"))
        );
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_describe_tool() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(102),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_describe_tool",
            "arguments": {
                "tool_name": "tantra_forecast_series"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");
        let data = &structured["data"];
        assert_eq!(data["tool_name"], "tantra_forecast_series");
        assert!(data["schema"]["inputSchema"].is_object());
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_describe_tool_unknown() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(103),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_describe_tool",
            "arguments": {
                "tool_name": "nonexistent_tool"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp {
        assert!(error.is_some());
    } else {
        panic!("expected error for unknown tool");
    }
}

#[tokio::test]
async fn test_gateway_read_result() {
    let server = McpServer::new();

    // First export a reference via the data store directly
    let uri = server.data_store.export(
        "ohlcv_test",
        serde_json::json!({"instrument": "NSE:RELIANCE-EQ", "close": "2500.00"}),
    );

    let msg = RpcMessage::Request {
        id: json!(104),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_read_result",
            "arguments": {
                "ref_id": uri,
                "offset": 0,
                "limit": 10
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");
        let data = &structured["data"];
        assert_eq!(data["ref_id"], uri);
        assert_eq!(data["data"]["instrument"], "NSE:RELIANCE-EQ");
        assert_eq!(data["data"]["close"], "2500.00");
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_read_result_unknown_ref() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(105),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_read_result",
            "arguments": {
                "ref_id": "$tantra/ref/does-not-exist"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp {
        assert!(error.is_some());
    } else {
        panic!("expected error for unknown reference");
    }
}

// ---------------------------------------------------------------------------
// Plan 0007 Track 1 Phase 1 Analytics Engine MCP Tools
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_tool_monte_carlo() {
    let server = McpServer::new();
    let returns = vec![
        0.01, -0.005, 0.02, -0.01, 0.015, -0.008, 0.012, 0.003, -0.004, 0.009, 0.014, -0.002,
        0.008, -0.015, 0.022, 0.005, -0.006, 0.011, 0.004, -0.003,
    ];
    let msg = RpcMessage::Request {
        id: json!(201),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_monte_carlo",
            "arguments": {
                "returns": returns,
                "num_sims": 150,
                "horizon": 25
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none(), "unexpected error: {:?}", error);
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");
        let data = &structured["data"];
        assert_eq!(data["simulations_run"], 150);
        assert!(data["median_max_drawdown"].as_f64().unwrap() >= 0.0);
        assert!(data["drawdown_95"].as_f64().unwrap() >= 0.0);
        assert!(data["prob_loss"].as_f64().unwrap() >= 0.0);

        // Check MetricGrid
        let blocks = structured["blocks"].as_array().expect("blocks");
        assert!(blocks.iter().any(|b| b["type"] == "metric_grid"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_tool_cointegration() {
    let server = McpServer::new();
    let n = 80;
    let mut series_x = Vec::with_capacity(n);
    let mut series_y = Vec::with_capacity(n);
    let mut x = 100.0;
    for i in 0..n {
        let step = ((i as f64 * 0.17).sin() * 2.0).round();
        x += step;
        let noise = (i as f64 * 0.73).cos() * 0.5;
        let y = 1.5 * x + 20.0 + noise;
        series_x.push(x);
        series_y.push(y);
    }

    let msg = RpcMessage::Request {
        id: json!(202),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_cointegration",
            "arguments": {
                "series_x": series_x,
                "series_y": series_y
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none(), "unexpected error: {:?}", error);
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");
        let data = &structured["data"];
        assert!((data["hedge_ratio"].as_f64().unwrap() - 1.5).abs() < 0.15);
        assert!(data["is_cointegrated"].as_bool().unwrap());
        assert!(data["adf_stat"].as_f64().unwrap() < 0.0);

        // Check MetricGrid
        let blocks = structured["blocks"].as_array().expect("blocks");
        assert!(blocks.iter().any(|b| b["type"] == "metric_grid"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_tool_walk_forward() {
    let server = McpServer::new();
    let mut returns = Vec::with_capacity(60);
    for i in 0..60 {
        returns.push(if i % 2 == 0 { 0.02 } else { -0.005 });
    }

    let msg = RpcMessage::Request {
        id: json!(203),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_walk_forward",
            "arguments": {
                "returns": returns,
                "train_size": 36,
                "test_size": 24
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none(), "unexpected error: {:?}", error);
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");
        let data = &structured["data"];
        assert!(data["is_annual_return"].as_f64().unwrap() > 0.0);
        assert!(data["oos_annual_return"].as_f64().unwrap() > 0.0);
        assert!(data["wfe"].as_f64().unwrap() > 0.0);

        // Check MetricGrid
        let blocks = structured["blocks"].as_array().expect("blocks");
        assert!(blocks.iter().any(|b| b["type"] == "metric_grid"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_tool_factor_attribution_regression() {
    let server = McpServer::new();
    let n = 40;
    let mut mkt = Vec::with_capacity(n);
    let mut smb = Vec::with_capacity(n);
    let mut asset = Vec::with_capacity(n);

    for i in 0..n {
        let f1 = (i as f64 * 0.2).sin() * 0.02;
        let f2 = (i as f64 * 0.5).cos() * 0.01;
        let r = 0.001 + 1.2 * f1 + 0.5 * f2 + ((i as f64).sin() * 0.001);
        mkt.push(f1);
        smb.push(f2);
        asset.push(r);
    }

    let msg = RpcMessage::Request {
        id: json!(204),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_factor_attribution",
            "arguments": {
                "asset_returns": asset,
                "factor_returns": {
                    "market": mkt,
                    "size": smb
                },
                "annualization_factor": 252.0
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none(), "unexpected error: {:?}", error);
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");
        let data = &structured["data"];
        assert_eq!(data["n_factors"], 2);
        assert_eq!(data["n_periods"], n);

        // Check MetricGrid and Table blocks
        let blocks = structured["blocks"].as_array().expect("blocks");
        assert!(blocks.iter().any(|b| b["type"] == "metric_grid"));
        assert!(blocks.iter().any(|b| b["type"] == "table"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_search_tools_analytics_category() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(205),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_search_tools",
            "arguments": {
                "query": "monte",
                "category": "analytics"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let data = &res["structuredContent"]["data"];
        assert_eq!(data["category"], "analytics");
        let tools = data["tools"].as_array().expect("tools array");
        assert!(tools.iter().any(|t| t["name"] == "tantra_monte_carlo"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_describe_tool_analytics() {
    let server = McpServer::new();
    for tool_name in &[
        "tantra_monte_carlo",
        "tantra_cointegration",
        "tantra_walk_forward",
        "tantra_factor_attribution",
    ] {
        let msg = RpcMessage::Request {
            id: json!(206),
            method: "tools/call".to_string(),
            params: json!({
                "name": "tantra_describe_tool",
                "arguments": {
                    "tool_name": tool_name
                }
            }),
        };

        let resp = server.handle_message(&msg).await.expect("response");
        if let RpcMessage::Response { result, error, .. } = resp {
            assert!(error.is_none());
            let res = result.unwrap();
            let data = &res["structuredContent"]["data"];
            assert_eq!(data["tool_name"], *tool_name);
            assert!(data["schema"]["inputSchema"].is_object());
        } else {
            panic!("unexpected response type");
        }
    }
}

// ---------------------------------------------------------------------------
// Plan 0007 Track 1 Phase 2: Portfolio Optimization & Allocation Tests
// ---------------------------------------------------------------------------

// Fake engine ports (real optimizer / Black-Scholes numerics are covered in
// tantra-runtime where the real adapters are wired; see tantra-agent gap 0022).

struct EqualWeightEngine;

impl AllocationEnginePort for EqualWeightEngine {
    fn optimize(
        &self,
        problem: &AllocationProblem,
    ) -> Result<BTreeMap<InstrumentId, Decimal>, QuantPortError> {
        let n = Decimal::from(problem.instruments.len());
        Ok(problem
            .instruments
            .iter()
            .map(|i| (i.clone(), Decimal::ONE / n))
            .collect())
    }

    fn multi_period_optimize(
        &self,
        problem: &AllocationProblem,
        config: &MultiPeriodConfig,
    ) -> Result<MultiPeriodPlan, QuantPortError> {
        let weights = self.optimize(problem)?;
        let steps = (0..config.periods)
            .map(|period| MultiPeriodStep {
                period,
                target_weights: weights.clone(),
                turnover: Decimal::ZERO,
                transaction_cost_incurred: Decimal::ZERO,
            })
            .collect();
        Ok(MultiPeriodPlan {
            steps,
            total_transaction_cost: Decimal::ZERO,
            total_turnover: Decimal::ZERO,
        })
    }
}

struct FixedGreeksPricer;

impl OptionPricingPort for FixedGreeksPricer {
    fn greeks(&self, _params: &OptionPricingParams) -> Result<OptionGreeks, QuantPortError> {
        Ok(OptionGreeks {
            price: Decimal::from(10),
            delta: Decimal::new(5, 1),
            gamma: Decimal::new(1, 2),
            theta: Decimal::new(-365, 2),
            vega: Decimal::from(25),
            rho: Decimal::from(5),
        })
    }
}

/// Validation must run before the engine check: an engine-less server still answers
/// `Invalid arguments`, never "not configured".
fn assert_invalid_args(error: Option<tantra_agent_mcp::RpcError>) {
    let err = error.expect("expected an RPC error");
    assert!(
        err.message.contains("Invalid arguments") && !err.message.contains("not configured"),
        "expected a validation error, got: {}",
        err.message
    );
}

fn faked_server() -> McpServer {
    McpServer::new()
        .with_allocation_engine(Arc::new(EqualWeightEngine))
        .with_option_pricing(Arc::new(FixedGreeksPricer))
}

async fn call_tool_rpc(
    server: &McpServer,
    id: i64,
    name: &str,
    arguments: serde_json::Value,
) -> RpcMessage {
    let msg = RpcMessage::Request {
        id: json!(id),
        method: "tools/call".to_string(),
        params: json!({ "name": name, "arguments": arguments }),
    };
    server.handle_message(&msg).await.expect("response")
}

fn dec(v: &serde_json::Value) -> f64 {
    v.as_str()
        .expect("decimal string")
        .parse()
        .expect("decimal")
}

#[tokio::test]
async fn test_tool_portfolio_optimize_with_fake_engine() {
    let server = faked_server();
    let resp = call_tool_rpc(
        &server,
        301,
        "tantra_portfolio_optimize",
        json!({
            "symbols": ["ASSET_A", "ASSET_B"],
            "expected_returns": [0.10, 0.12],
            "covariance_matrix": [[1.0, 0.5], [0.5, 1.0]],
            "objective": "mean_variance",
            "risk_free_rate": 0.0
        }),
    )
    .await;
    let RpcMessage::Response { result, error, .. } = resp else {
        panic!("unexpected response type");
    };
    assert!(error.is_none(), "unexpected error: {:?}", error);
    let structured = &result.unwrap()["structuredContent"];
    assert_eq!(structured["schema"], "tantra/result/v1");
    assert_eq!(structured["status"], "ok");
    let data = &structured["data"];
    assert_eq!(data["objective"], "mean_variance");
    let weights = data["weights"].as_array().expect("weights array");
    assert_eq!(weights.len(), 2);
    let total: f64 = weights.iter().map(|w| dec(&w["weight"])).sum();
    assert!((total - 1.0).abs() < 1e-9);
    assert!((dec(&weights[0]["weight"]) - 0.5).abs() < 1e-9);
    // w = (0.5, 0.5): return = 0.11, variance = 0.25 + 0.25 + 2 * 0.25 * 0.5 = 0.75
    assert!((dec(&data["expected_return"]) - 0.11).abs() < 1e-9);
    assert!((dec(&data["variance"]) - 0.75).abs() < 1e-9);
    assert!((dec(&data["effective_assets"]) - 2.0).abs() < 1e-9);
    let blocks = structured["blocks"].as_array().expect("blocks");
    assert!(blocks.iter().any(|b| b["type"] == "metric_grid"));
    assert!(blocks.iter().any(|b| b["type"] == "table"));
}

#[tokio::test]
async fn test_tool_multi_period_optimize_with_fake_engine() {
    let server = faked_server();
    let resp = call_tool_rpc(
        &server,
        306,
        "tantra_multi_period_optimize",
        json!({
            "symbols": ["A", "B"],
            "covariance_matrix": [[0.04, 0.0], [0.0, 0.16]],
            "objective": "risk_parity",
            "periods": 3
        }),
    )
    .await;
    let RpcMessage::Response { result, error, .. } = resp else {
        panic!("unexpected response type");
    };
    assert!(error.is_none(), "unexpected error: {:?}", error);
    let structured = &result.unwrap()["structuredContent"];
    assert_eq!(structured["status"], "ok");
    let steps = structured["data"]["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 3);
    for step in steps {
        assert_eq!(dec(&step["turnover"]), 0.0);
        assert_eq!(step["target_weights"].as_array().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn test_tool_price_derivatives_with_fake_pricer() {
    let server = faked_server();
    let resp = call_tool_rpc(
        &server,
        401,
        "tantra_price_derivatives",
        json!({
            "spot": 100.0,
            "strike": 100.0,
            "t_years": 1.0,
            "risk_free_rate": 0.05,
            "volatility": 0.20,
            "option_type": "call"
        }),
    )
    .await;
    let RpcMessage::Response { result, error, .. } = resp else {
        panic!("unexpected response type");
    };
    assert!(error.is_none(), "unexpected error: {:?}", error);
    let structured = &result.unwrap()["structuredContent"];
    assert_eq!(structured["status"], "ok");
    let data = &structured["data"];
    assert_eq!(data["option_type"], "call");
    assert_eq!(data["moneyness"], "ATM");
    assert_eq!(dec(&data["price"]), 10.0);
    assert_eq!(dec(&data["delta"]), 0.5);
    assert_eq!(dec(&data["gamma"]), 0.01);
    assert_eq!(dec(&data["vega"]), 25.0);
    assert_eq!(dec(&data["rho"]), 5.0);
    assert!((dec(&data["theta_daily"]) - (-3.65 / 252.0)).abs() < 1e-9);
    assert_eq!(dec(&data["intrinsic_value"]), 0.0);
    assert_eq!(dec(&data["time_value"]), 10.0);
    assert_eq!(structured["blocks"].as_array().expect("blocks").len(), 2);
}

#[tokio::test]
async fn test_tool_price_derivatives_put_moneyness_with_fake_pricer() {
    let server = faked_server();
    let resp = call_tool_rpc(
        &server,
        402,
        "tantra_price_derivatives",
        json!({
            "spot": 100.0,
            "strike": 105.0,
            "t_years": 0.5,
            "risk_free_rate": 0.05,
            "volatility": 0.20,
            "option_type": "put",
            "dividend_yield": 0.01
        }),
    )
    .await;
    let RpcMessage::Response { result, error, .. } = resp else {
        panic!("unexpected response type");
    };
    assert!(error.is_none(), "unexpected error: {:?}", error);
    let data = &result.unwrap()["structuredContent"]["data"];
    assert_eq!(data["option_type"], "put");
    assert_eq!(data["moneyness"], "ITM");
    assert_eq!(dec(&data["intrinsic_value"]), 5.0);
    assert_eq!(dec(&data["time_value"]), 5.0);
}

#[tokio::test]
async fn test_quant_tools_without_engines_report_not_configured() {
    let server = McpServer::new();
    let cases = [
        (
            "tantra_portfolio_optimize",
            json!({
                "symbols": ["A", "B"],
                "covariance_matrix": [[0.04, 0.0], [0.0, 0.16]],
                "objective": "risk_parity"
            }),
        ),
        (
            "tantra_multi_period_optimize",
            json!({
                "symbols": ["A", "B"],
                "covariance_matrix": [[0.04, 0.0], [0.0, 0.16]],
                "objective": "risk_parity",
                "periods": 2
            }),
        ),
        (
            "tantra_price_derivatives",
            json!({
                "spot": 100.0,
                "strike": 100.0,
                "t_years": 1.0,
                "risk_free_rate": 0.05,
                "volatility": 0.20,
                "option_type": "call"
            }),
        ),
    ];
    for (i, (name, args)) in cases.into_iter().enumerate() {
        let resp = call_tool_rpc(&server, 500 + i as i64, name, args).await;
        let RpcMessage::Response { error, .. } = resp else {
            panic!("unexpected response type");
        };
        let text = format!("{:?}", error.expect("expected error"));
        assert!(text.contains("not configured"), "{name}: {text}");
    }
}

#[tokio::test]
async fn test_tool_portfolio_optimize_validation_errors() {
    let server = McpServer::new();

    // 1. Missing covariance matrix
    let msg1 = RpcMessage::Request {
        id: json!(305),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_portfolio_optimize",
            "arguments": {
                "objective": "mean_variance"
            }
        }),
    };
    let resp1 = server.handle_message(&msg1).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp1 {
        assert_invalid_args(error);
    } else {
        panic!("expected error");
    }

    // 2. Missing expected_returns for mean_variance
    let msg2 = RpcMessage::Request {
        id: json!(306),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_portfolio_optimize",
            "arguments": {
                "covariance_matrix": [[1.0, 0.0], [0.0, 1.0]],
                "objective": "mean_variance"
            }
        }),
    };
    let resp2 = server.handle_message(&msg2).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp2 {
        assert_invalid_args(error);
    } else {
        panic!("expected error");
    }

    // 3. Dimension mismatch between matrix and expected_returns
    let msg3 = RpcMessage::Request {
        id: json!(307),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_portfolio_optimize",
            "arguments": {
                "expected_returns": [0.10],
                "covariance_matrix": [[1.0, 0.0], [0.0, 1.0]],
                "objective": "mean_variance"
            }
        }),
    };
    let resp3 = server.handle_message(&msg3).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp3 {
        assert_invalid_args(error);
    } else {
        panic!("expected error");
    }
}

#[tokio::test]
async fn test_gateway_search_tools_allocation_category() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(308),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_search_tools",
            "arguments": {
                "query": "optimize",
                "category": "allocation"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let data = &res["structuredContent"]["data"];
        assert_eq!(data["category"], "allocation");
        let tools = data["tools"].as_array().expect("tools array");
        assert!(
            tools
                .iter()
                .any(|t| t["name"] == "tantra_portfolio_optimize")
        );
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_describe_tool_allocation() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(309),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_describe_tool",
            "arguments": {
                "tool_name": "tantra_portfolio_optimize"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let data = &res["structuredContent"]["data"];
        assert_eq!(data["tool_name"], "tantra_portfolio_optimize");
        assert_eq!(data["schema"]["category"], "allocation");
        assert!(data["schema"]["inputSchema"].is_object());
    } else {
        panic!("unexpected response type");
    }
}

// ---------------------------------------------------------------------------
// Plan 0007 Track 1 Phase 3 Derivatives Pricing & Volatility MCP Tools
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_tool_price_derivatives_validation_errors() {
    let server = McpServer::new();

    // 1. Negative spot
    let msg_neg_spot = RpcMessage::Request {
        id: json!(403),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_price_derivatives",
            "arguments": {
                "spot": -100.0,
                "strike": 100.0,
                "t_years": 1.0,
                "risk_free_rate": 0.05,
                "volatility": 0.20,
                "option_type": "call"
            }
        }),
    };
    let resp = server
        .handle_message(&msg_neg_spot)
        .await
        .expect("response");
    if let RpcMessage::Response { error, .. } = resp {
        assert_invalid_args(error);
    } else {
        panic!("expected error");
    }

    // 2. Invalid option type
    let msg_bad_type = RpcMessage::Request {
        id: json!(404),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_price_derivatives",
            "arguments": {
                "spot": 100.0,
                "strike": 100.0,
                "t_years": 1.0,
                "risk_free_rate": 0.05,
                "volatility": 0.20,
                "option_type": "straddle"
            }
        }),
    };
    let resp2 = server
        .handle_message(&msg_bad_type)
        .await
        .expect("response");
    if let RpcMessage::Response { error, .. } = resp2 {
        assert_invalid_args(error);
    } else {
        panic!("expected error");
    }
}

#[tokio::test]
async fn test_tool_garch_volatility() {
    let server = McpServer::new();
    let mut returns = Vec::new();
    for i in 0..100 {
        let scale = if (30..60).contains(&i) { 0.025 } else { 0.007 };
        let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
        returns.push(sign * scale);
    }

    let msg = RpcMessage::Request {
        id: json!(405),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_garch_volatility",
            "arguments": {
                "returns": returns,
                "p": 1,
                "q": 1,
                "forecast_horizon": 5,
                "annualization": 252.0
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none(), "unexpected error: {:?}", error);
        let res = result.unwrap();
        let structured = &res["structuredContent"];
        assert_eq!(structured["schema"], "tantra/result/v1");
        assert_eq!(structured["status"], "ok");

        let data = &structured["data"];
        let persistence = data["persistence"].as_f64().unwrap();
        let alpha = data["alpha"].as_f64().unwrap();
        let beta = data["beta"].as_f64().unwrap();
        let omega = data["omega"].as_f64().unwrap();
        let forecasts = data["forecast_volatilities"].as_array().unwrap();

        assert!(persistence > 0.0 && persistence < 1.0);
        assert!(alpha > 0.0);
        assert!(beta > 0.0);
        assert!(omega > 0.0);
        assert_eq!(forecasts.len(), 5);

        let blocks = structured["blocks"].as_array().expect("blocks");
        assert_eq!(blocks.len(), 2);
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_tool_garch_volatility_validation_errors() {
    let server = McpServer::new();

    // 1. Missing returns
    let msg_missing = RpcMessage::Request {
        id: json!(406),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_garch_volatility",
            "arguments": {}
        }),
    };
    let resp = server.handle_message(&msg_missing).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp {
        assert!(error.is_some(), "expected error for missing returns");
    }

    // 2. Insufficient data
    let msg_short = RpcMessage::Request {
        id: json!(407),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_garch_volatility",
            "arguments": {
                "returns": [0.01, -0.01, 0.02]
            }
        }),
    };
    let resp2 = server.handle_message(&msg_short).await.expect("response");
    if let RpcMessage::Response { error, .. } = resp2 {
        assert!(error.is_some(), "expected error for insufficient data");
    }
}

#[tokio::test]
async fn test_gateway_search_tools_derivatives_category() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(408),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_search_tools",
            "arguments": {
                "query": "derivatives",
                "category": "derivatives"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let data = &res["structuredContent"]["data"];
        assert_eq!(data["category"], "derivatives");
        let tools = data["tools"].as_array().expect("tools array");
        assert!(
            tools
                .iter()
                .any(|t| t["name"] == "tantra_price_derivatives")
        );
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_search_tools_volatility_category() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(409),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_search_tools",
            "arguments": {
                "query": "garch",
                "category": "volatility"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let data = &res["structuredContent"]["data"];
        assert_eq!(data["category"], "volatility");
        let tools = data["tools"].as_array().expect("tools array");
        assert!(tools.iter().any(|t| t["name"] == "tantra_garch_volatility"));
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_describe_tool_derivatives() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(410),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_describe_tool",
            "arguments": {
                "tool_name": "tantra_price_derivatives"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let data = &res["structuredContent"]["data"];
        assert_eq!(data["tool_name"], "tantra_price_derivatives");
        assert_eq!(data["schema"]["category"], "derivatives");
        assert!(data["schema"]["inputSchema"].is_object());
    } else {
        panic!("unexpected response type");
    }
}

#[tokio::test]
async fn test_gateway_describe_tool_volatility() {
    let server = McpServer::new();
    let msg = RpcMessage::Request {
        id: json!(411),
        method: "tools/call".to_string(),
        params: json!({
            "name": "tantra_describe_tool",
            "arguments": {
                "tool_name": "tantra_garch_volatility"
            }
        }),
    };

    let resp = server.handle_message(&msg).await.expect("response");
    if let RpcMessage::Response { result, error, .. } = resp {
        assert!(error.is_none());
        let res = result.unwrap();
        let data = &res["structuredContent"]["data"];
        assert_eq!(data["tool_name"], "tantra_garch_volatility");
        assert_eq!(data["schema"]["category"], "volatility");
        assert!(data["schema"]["inputSchema"].is_object());
    } else {
        panic!("unexpected response type");
    }
}

// Fixed trade log vectors (rf = 0, periods_per_year = 4 so sqrt(ppy) = 2):
//   pnls = [1500, -500, 2200, 800]; mean = 1000; sample std = 1151.8100...
//   sharpe  = 1000 / 1151.81 * 2 = 1.7364 (python statistics.stdev)
//   sortino = 1000 / sqrt(500^2 / 4) * 2 = 8 (population-n downside deviation)
//   equity = 1500, 1000, 3200, 4000; peak 1500 -> max_drawdown = 500
//   win_rate = 3/4 = 75
fn fixed_metrics_log() -> serde_json::Value {
    json!([
        { "pnl": "1500" }, { "pnl": "-500" }, { "pnl": "2200" }, { "pnl": "800" }
    ])
}

fn fixed_metrics_config() -> serde_json::Value {
    json!({ "risk_free_rate": "0", "periods_per_year": 4, "num_trials": 1 })
}

#[test]
fn test_metrics_calculator_fixed_vectors() {
    let svc = tantra_agent_mcp::tools::MetricsCalculatorService::new();
    let out = svc
        .compute(&fixed_metrics_log(), None, Some(&fixed_metrics_config()))
        .expect("metrics");
    assert_eq!(out["sharpe"], json!("1.7364"));
    assert_eq!(out["sortino"], json!("8"));
    assert_eq!(out["max_drawdown"], json!("500"));
    assert_eq!(out["win_rate"], json!("75"));
    assert_eq!(out["total_trades"], 4);
    assert_eq!(out["expected_max_sharpe"], json!("0"));
    assert!(out.get("otr").is_none());
    assert!(out.get("pbo").is_none());
}

#[test]
fn test_metrics_calculator_parity_with_core() {
    use tantra_core::{QuantSeries, sharpe_ratio, sortino_ratio};
    let pnls: Vec<Decimal> = [1500, -500, 2200, 800]
        .iter()
        .map(|v| Decimal::from(*v))
        .collect();
    let series = QuantSeries::new(pnls);
    let four = Decimal::from(4);
    let sharpe = sharpe_ratio(&series, Decimal::ZERO, four).expect("sharpe");
    let sortino = sortino_ratio(&series, Decimal::ZERO, four).expect("sortino");
    let svc = tantra_agent_mcp::tools::MetricsCalculatorService::new();
    let out = svc
        .compute(&fixed_metrics_log(), None, Some(&fixed_metrics_config()))
        .expect("metrics");
    assert_eq!(
        out["sharpe"],
        json!(sharpe.round_dp(4).normalize().to_string())
    );
    assert_eq!(
        out["sortino"],
        json!(sortino.round_dp(4).normalize().to_string())
    );
}

//! End-to-end: raw-HTTP LLM calls report spans to a Respan-style collector.
//!
//! Phase 1 pins the off state (no exporter installed → the call works and
//! nothing is exported). Phase 2 pins the wire format the collector
//! receives: OTLP/HTTP JSON with bearer auth, exactly like the JS SDK's
//! OTLPTraceExporter sends.

use nexora_game_studio_lib::llm::{
    self, ChatMessage, ChatRequest, LlmConfig, LlmProvider, LlmProviderConfig, MessageRole,
};
use nexora_game_studio_lib::respan;
use test_support::{MockHttpServer, json_response};

fn custom_config(base_url: &str, model: &str) -> LlmConfig {
    let mut config = LlmConfig {
        active_provider: LlmProvider::Custom,
        ..Default::default()
    };
    config.providers.insert(
        LlmProvider::Custom,
        LlmProviderConfig {
            provider: LlmProvider::Custom,
            api_key: None,
            model: model.into(),
            enabled: true,
            base_url: Some(base_url.to_string()),
        },
    );
    config
}

fn chat_request() -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage {
            role: MessageRole::User,
            content: "Hello prompt".into(),
        }],
        max_tokens: Some(64),
        temperature: Some(0.2),
        images: Vec::new(),
    }
}

/// OpenAI-compatible fixture the Custom provider parses.
fn llm_response(model: &str) -> Vec<u8> {
    json_response(
        200,
        "OK",
        &serde_json::json!({
            "choices": [{
                "message": {"role": "assistant", "content": "Hello from the model"},
                "finish_reason": "stop"
            }],
            "model": model,
            "usage": {"total_tokens": 42}
        })
        .to_string(),
    )
}

fn attr_value<'a>(span: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|attribute| attribute["key"] == key)?["value"]["stringValue"]
        .as_str()
}

#[test]
fn llm_chat_reports_a_span_only_when_tracing_is_on() {
    // --- Phase 1: tracing off — the call succeeds and exports nothing. ---
    assert!(!respan::install(None));
    let off_llm = MockHttpServer::serve(vec![llm_response("nexora-off-model")]);
    let config = custom_config(&format!("{}/v1", off_llm.base_url()), "nexora-off-model");
    let response = tauri::async_runtime::block_on(llm::chat(&config, chat_request()))
        .expect("chat works without tracing");
    assert_eq!(response.content, "Hello from the model");
    off_llm.join();

    // --- Phase 2: tracing on — the span arrives as OTLP/HTTP JSON. ---
    let collector = MockHttpServer::serve_with(1, |_, _| json_response(200, "OK", "{}"));
    let tracing_config =
        respan::RespanConfig::new("test-key", Some(collector.base_url())).expect("key set");
    assert!(respan::install(Some(tracing_config)));
    assert!(respan::enabled());

    let traced_llm = MockHttpServer::serve(vec![llm_response("nexora-traced-model")]);
    let config = custom_config(
        &format!("{}/v1", traced_llm.base_url()),
        "nexora-traced-model",
    );
    let response = tauri::async_runtime::block_on(llm::chat(&config, chat_request()))
        .expect("chat works with tracing");
    assert_eq!(response.tokens_used, Some(42));
    traced_llm.join();

    let requests = collector.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert!(request.request_line().starts_with("POST /api/v2/traces"));
    assert!(
        request
            .head()
            .to_lowercase()
            .contains("authorization: bearer test-key")
    );

    let body: serde_json::Value = serde_json::from_str(&request.body_string()).expect("OTLP JSON");
    let span = &body["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["name"], "llm.chat");
    assert_eq!(span["status"]["code"], 1);
    assert!(span["traceId"].as_str().unwrap().len() == 32);
    assert!(span["spanId"].as_str().unwrap().len() == 16);
    // A leaked span from phase 1 would carry the off-model name here.
    assert_eq!(
        attr_value(span, "llm.model_name"),
        Some("nexora-traced-model")
    );
    assert_eq!(attr_value(span, "llm.provider"), Some("Custom"));
    assert_eq!(attr_value(span, "openinference.span.kind"), Some("LLM"));
    assert_eq!(
        attr_value(span, "output.value"),
        Some("Hello from the model")
    );
    assert_eq!(attr_value(span, "llm.token_count.total"), Some("42"));
    assert!(
        attr_value(span, "input.value")
            .unwrap_or_default()
            .contains("Hello prompt")
    );
}

use std::fs;
use std::sync::Arc;

use athena::providers::ollama::{build_ollama_request, parse_ollama_response};
use athena::providers::openai_compat::{build_openai_request, parse_openai_response};
use athena::{
    CustomProvidersConfig, Message, Model, ProviderRegistry, ProviderUpsertInput, SwitchableModel,
    ToolCall, ToolResult, ToolRisk, ToolSpec,
};

fn sample_tools() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "read_file".into(),
        description: "Reads a file".into(),
        risk: ToolRisk::ReadOnly,
        parameters:
            r#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}"#
                .into(),
    }]
}

#[test]
fn openai_compat_round_trips_messages_and_tool_calls() {
    let msgs = vec![
        Message::system("sys"),
        Message::user("read Cargo.toml"),
        Message::assistant(
            "",
            vec![ToolCall {
                id: "call_1".into(),
                name: "read_file".into(),
                args: r#"{"path":"Cargo.toml"}"#.into(),
            }],
        ),
        Message::tool_result(&ToolResult {
            call_id: "call_1".into(),
            name: "read_file".into(),
            output: "[package]".into(),
            is_error: false,
        }),
    ];

    let req = build_openai_request("deepseek-chat", &msgs, &sample_tools());
    assert_eq!(req["model"], "deepseek-chat");
    assert_eq!(req["messages"][2]["tool_calls"][0]["id"], "call_1");
    assert_eq!(req["messages"][3]["role"], "tool");
    assert_eq!(req["tools"][0]["function"]["name"], "read_file");

    let raw_resp = r#"{
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_abc",
                    "type": "function",
                    "function": {
                        "name": "read_file",
                        "arguments": "{\"path\":\"Cargo.toml\"}"
                    }
                }]
            }
        }]
    }"#;
    let parsed = parse_openai_response(raw_resp).unwrap();
    assert_eq!(parsed.text, "");
    assert_eq!(parsed.tool_calls.len(), 1);
    assert_eq!(parsed.tool_calls[0].id, "call_abc");
    assert_eq!(parsed.tool_calls[0].name, "read_file");
    assert_eq!(parsed.tool_calls[0].args, r#"{"path":"Cargo.toml"}"#);
}

#[test]
fn ollama_round_trips_tool_calls_with_object_arguments() {
    let msgs = vec![Message::user("read Cargo.toml")];
    let req = build_ollama_request("qwen3:8b", &msgs, &sample_tools());
    assert_eq!(req["model"], "qwen3:8b");
    assert_eq!(req["stream"], false);
    assert_eq!(req["think"], false);

    let raw_resp = r#"{
        "message": {
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "function": {
                    "name": "read_file",
                    "arguments": { "path": "Cargo.toml" }
                }
            }]
        }
    }"#;
    let mut seq = 1usize;
    let parsed = parse_ollama_response(raw_resp, &mut seq).unwrap();
    assert_eq!(parsed.tool_calls.len(), 1);
    assert_eq!(parsed.tool_calls[0].id, "ollama_call_1");
    assert_eq!(parsed.tool_calls[0].name, "read_file");
    assert!(parsed.tool_calls[0].args.contains("Cargo.toml"));
}

#[test]
fn registry_validates_missing_keys_and_switches_models() {
    let registry = Arc::new(ProviderRegistry {
        ollama_host: "http://127.0.0.1:1".into(),
        ollama_default_model: None,
        anthropic_base_url: "https://api.anthropic.com".into(),
        anthropic_api_key: None,
        anthropic_default_model: "claude-sonnet-4-6".into(),
        openai_base_url: "https://api.openai.com/v1".into(),
        openai_api_key: None,
        openai_default_model: "gpt-4o-mini".into(),
        deepseek_base_url: "https://api.deepseek.com/v1".into(),
        deepseek_api_key: None,
        deepseek_default_model: "deepseek-chat".into(),
        preferred_provider: Some("demo".into()),
        preferred_model: None,
    });

    let mut model = SwitchableModel::from_registry(Arc::clone(&registry));
    assert_eq!(
        model.model_label(),
        Some(("demo".to_string(), "demo".to_string()))
    );

    let err_openai = model.switch_model("openai", None).unwrap_err();
    assert!(err_openai.contains("OPENAI_API_KEY"));

    let err_ds = model.switch_model("deepseek", None).unwrap_err();
    assert!(err_ds.contains("DEEPSEEK_API_KEY"));

    let (p, m) = model.switch_model("ollama", Some("qwen3:1.7b")).unwrap();
    assert_eq!(p, "ollama");
    assert_eq!(m, "qwen3:1.7b");
    assert_eq!(
        model.model_label(),
        Some(("ollama".to_string(), "qwen3:1.7b".to_string()))
    );
}

#[test]
fn providers_handle_non_object_ollama_args_array_openai_content_and_monotonic_ids() {
    use athena::providers::ollama::{build_ollama_request, parse_ollama_response};
    use athena::providers::openai_compat::parse_openai_response_with_counter;

    // 1. Ollama non-object JSON args (null, array, string) must always encode as a JSON object.
    let msgs = vec![
        Message::user("hi"),
        Message::assistant(
            "",
            vec![
                ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    args: "null".into(),
                },
                ToolCall {
                    id: "c2".into(),
                    name: "read_file".into(),
                    args: "[1,2]".into(),
                },
            ],
        ),
    ];
    let req = build_ollama_request("qwen3:8b", &msgs, &[]);
    let calls = req["messages"][1]["tool_calls"].as_array().unwrap();
    assert!(calls[0]["function"]["arguments"].is_object());
    assert!(calls[1]["function"]["arguments"].is_object());

    // Ollama null arguments parse cleanly to "{}" instead of "null".
    let mut seq = 1;
    let parsed_ollama = parse_ollama_response(
        r#"{"message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"current_time","arguments":null}}]}}"#,
        &mut seq,
    )
    .unwrap();
    assert_eq!(parsed_ollama.tool_calls[0].args, "{}");

    // 2. OpenAI array content parts concatenate cleanly and missing tool_call IDs stay monotonic.
    let mut oai_seq = 1;
    let r1 = parse_openai_response_with_counter(
        r#"{"choices":[{"message":{"role":"assistant","content":[{"type":"text","text":"Hello "},{"type":"text","text":"world"}],"tool_calls":[{"function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]}}]}"#,
        &mut oai_seq,
    )
    .unwrap();
    assert_eq!(r1.text, "Hello world");
    assert_eq!(r1.tool_calls[0].id, "call_1");

    let r2 = parse_openai_response_with_counter(
        r#"{"choices":[{"message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"read_file","arguments":"{\"path\":\"b\"}"}}]}}]}"#,
        &mut oai_seq,
    )
    .unwrap();
    assert_eq!(r2.tool_calls[0].id, "call_2");
}

#[test]
fn custom_providers_persist_mask_keys_and_switch_models() {
    let dir = std::env::temp_dir().join(format!(
        "athena_custom_prov_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);

    let mut cfg = CustomProvidersConfig::default();
    cfg.upsert(ProviderUpsertInput {
        id: "OpenRouter".into(),
        name: "OpenRouter".into(),
        protocol: "chat_completions".into(),
        base_url: "https://openrouter.ai/api/v1/".into(),
        api_key: Some("sk-secret-key-7890".into()),
        clear_key: false,
        default_model: "anthropic/claude-sonnet-4".into(),
        models: vec![],
        context_window: Some(200_000),
        set_default: false,
    })
    .unwrap();
    cfg.upsert(ProviderUpsertInput {
        id: "local-vllm".into(),
        name: "Local vLLM".into(),
        protocol: "openai_compat".into(),
        base_url: "http://127.0.0.1:8000/v1".into(),
        api_key: None,
        clear_key: false,
        default_model: "qwen-local".into(),
        models: vec![],
        context_window: Some(65_536),
        set_default: false,
    })
    .unwrap();
    cfg.upsert(ProviderUpsertInput {
        id: "claude-proxy".into(),
        name: "Claude Proxy".into(),
        protocol: "anthropic_messages".into(),
        base_url: "https://proxy.example.com".into(),
        api_key: Some("ant-key-9999".into()),
        clear_key: false,
        default_model: "claude-sonnet-4-6".into(),
        models: vec![],
        context_window: Some(250_000),
        set_default: false,
    })
    .unwrap();

    // Preserves stored API key when updating default_model with blank key.
    cfg.upsert(ProviderUpsertInput {
        id: "openrouter".into(),
        name: "".into(),
        protocol: "chat_completions".into(),
        base_url: "https://openrouter.ai/api/v1".into(),
        api_key: None,
        clear_key: false,
        default_model: "openai/gpt-4.1".into(),
        models: vec![],
        context_window: None,
        set_default: false,
    })
    .unwrap();

    cfg.save_to_dir(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.join("providers.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let reloaded = CustomProvidersConfig::load_from_dir(&dir);
    let registry = Arc::new(ProviderRegistry::default());
    let descs = registry.descriptors_with_custom(&reloaded);
    let or_desc = descs.iter().find(|d| d.id == "openrouter").unwrap();
    assert!(or_desc.configured);
    assert!(or_desc.is_custom);
    assert_eq!(or_desc.default_model, "openai/gpt-4.1");
    assert_eq!(or_desc.key_hint.as_deref(), Some("sk-sec...7890"));
    assert_ne!(or_desc.key_hint.as_deref(), Some("sk-secret-key-7890"));

    let vllm_desc = descs.iter().find(|d| d.id == "local-vllm").unwrap();
    assert!(vllm_desc.configured, "local URL allows keyless connection");

    let mut live_model = SwitchableModel::from_registry_with_dir(Arc::clone(&registry), dir.clone());
    assert_eq!(
        live_model.switch_model("openrouter", None).unwrap(),
        ("openrouter".to_string(), "openai/gpt-4.1".to_string())
    );
    assert_eq!(live_model.context_window(), Some(200_000));

    assert_eq!(
        live_model.switch_model("local-vllm", None).unwrap(),
        ("local-vllm".to_string(), "qwen-local".to_string())
    );
    assert_eq!(live_model.context_window(), Some(65_536));

    assert_eq!(
        live_model.switch_model("claude-proxy", None).unwrap(),
        ("claude-proxy".to_string(), "claude-sonnet-4-6".to_string())
    );
    assert_eq!(live_model.context_window(), Some(250_000));

    // Clearing key removes stored secret and marks remote provider unconfigured.
    let mut mut_cfg = reloaded;
    mut_cfg
        .upsert(ProviderUpsertInput {
            id: "openrouter".into(),
            name: "OpenRouter".into(),
            protocol: "chat_completions".into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            api_key: None,
            clear_key: true,
            default_model: "openai/gpt-4.1".into(),
            models: vec![],
            context_window: None,
            set_default: false,
        })
        .unwrap();
    assert!(mut_cfg.providers["openrouter"].api_key.is_none());
    assert!(mut_cfg.remove("openrouter"));

    let _ = fs::remove_dir_all(&dir);
}

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use athena::providers::openai_compat::{build_openai_request_with_options, parse_openai_response};
use athena::{
    Agent, AgentConfig, CompactionConfig, ConversationHistory, InMemoryStore, Message, Model,
    ModelOutput, OpenAICompatModel, PermissionMode, ProviderRegistry, Role, SkillRegistry,
    TokenUsage, ToolCall, ToolRegistry, ToolResult, ToolSpec, Workspace, register_skill_tool,
    register_workspace_tools,
};

fn temp_dir(prefix: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{n}_{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn synthetic_rust_file(name: &str, blocks: usize) -> String {
    let mut out = format!("// Synthetic Rust module: {name}\n");
    for i in 0..blocks {
        out.push_str(&format!(
            "pub struct Component{i} {{\n    pub id: u64,\n    pub label: String,\n    pub retries: usize,\n}}\n\nimpl Component{i} {{\n    pub fn process(&self, input: &str) -> String {{\n        format!(\"{{}}:{{}}:{{}}\", self.id, self.label, input.len())\n    }}\n}}\n\n"
        ));
    }
    out
}

/// Live DeepSeek prompt-cache benchmark (`cargo test --test prompt_cache_test deepseek_live_cache_benchmark -- --ignored --nocapture`).
/// Uses a unique run nonce in the static system prompt so every run starts from a 100% cold cache.
#[test]
#[ignore]
fn deepseek_live_cache_benchmark() {
    let registry = ProviderRegistry::from_env();
    let api_key = registry
        .deepseek_api_key
        .clone()
        .expect("DEEPSEEK_API_KEY must be set to run live DeepSeek benchmark");
    let model = OpenAICompatModel::new(
        "deepseek",
        &registry.deepseek_base_url,
        api_key,
        &registry.deepseek_default_model,
    )
    .expect("construct DeepSeek model");

    let ws_dir = temp_dir("athena_ds_cache_bench");
    fs::create_dir_all(ws_dir.join(".athena/skills/rust-review")).unwrap();
    fs::write(
        ws_dir.join(".athena/skills/rust-review/SKILL.md"),
        "---\nname: rust-review\ndescription: Rust code quality checklist\n---\nAlways check: 1) error handling without unwrap, 2) bounded allocations, 3) atomic writes.",
    )
    .unwrap();

    let ws = Workspace::open("ws-bench", &ws_dir).unwrap();
    let skills = SkillRegistry::with_roots(vec![ws_dir.join(".athena/skills")], Vec::new());
    let mut tools = ToolRegistry::new();
    register_workspace_tools(&mut tools, ws);
    register_skill_tool(&mut tools, skills.clone());

    let run_nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sys_prompt = format!(
        "You are Athena, a concise Rust engineering assistant. Always answer in at most 8 words without calling any tools. BenchNonce={run_nonce}"
    );

    let mut history = ConversationHistory::with_store(
        format!("bench-{run_nonce}"),
        &sys_prompt,
        Box::new(InMemoryStore::new()),
    );

    // Seed Turn 1's large read_file observation (~2,800 tokens) so T1..T5 isolate:
    //   T1: Cold start (populates DeepSeek disk cache)
    //   T2: Steady follow-up (Turn 1 still inside keep_turns=2)
    //   T3: Turn 1 slips outside keep_turns=2 (isolates sliding-window micro-pruning cache bust!)
    //   T4: Mid-session `activate_skill` (isolates System Prompt mutation cache bust!)
    //   T5: Steady follow-up after skill pin
    let file_a = synthetic_rust_file("engine_core.rs", 55);
    history
        .append_message(
            Message::user("Read engine_core.rs for review."),
            "deepseek",
            "deepseek-chat",
        )
        .unwrap();
    history
        .append_message(
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "call_bench_1".into(),
                    name: "read_file".into(),
                    args: r#"{"path":"engine_core.rs"}"#.into(),
                }],
            ),
            "deepseek",
            "deepseek-chat",
        )
        .unwrap();
    history
        .append_message(
            Message::tool_result(&ToolResult {
                call_id: "call_bench_1".into(),
                name: "read_file".into(),
                output: file_a,
                is_error: false,
            }),
            "deepseek",
            "deepseek-chat",
        )
        .unwrap();
    history
        .append_message(
            Message::assistant("Loaded engine_core.rs with 55 components.", vec![]),
            "deepseek",
            "deepseek-chat",
        )
        .unwrap();

    let mut agent = Agent::with_history(
        model,
        tools,
        AgentConfig {
            system_prompt: sys_prompt,
            max_steps: 2,
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
        history,
        None,
    )
    .with_skills(skills)
    .with_compaction_config(CompactionConfig::default());

    println!("\n=== DeepSeek Live Cache Benchmark (nonce={run_nonce}) ===");
    println!(
        "{:<6} {:<30} {:>10} {:>10} {:>10} {:>9}",
        "Turn", "Scenario", "PromptTok", "HitTok", "MissTok", "HitRate"
    );

    let prompts = [
        (
            "T1",
            "Cold start (warmup)",
            "How many components are in engine_core.rs?",
        ),
        (
            "T2",
            "Steady follow-up",
            "What fields does Component0 have?",
        ),
        (
            "T3",
            "Turn>keep_turns (prune boundary)",
            "What method does Component0 implement?",
        ),
        (
            "T4",
            "Mid-session /skill use",
            "Name one item from the rust-review checklist.",
        ),
        ("T5", "Steady follow-up after skill", "Reply with OK only."),
    ];

    let mut total_prompt = 0u64;
    let mut total_hit = 0u64;
    let mut steady_prompt = 0u64;
    let mut steady_hit = 0u64;

    for (idx, (label, desc, prompt)) in prompts.iter().enumerate() {
        if idx == 3 {
            agent.activate_skill("rust-review").unwrap();
        }
        let out = agent.prompt(prompt).expect("DeepSeek turn succeeded");
        let u = out.usage;
        total_prompt += u.prompt_tokens;
        total_hit += u.cached_tokens;
        if idx >= 1 {
            steady_prompt += u.prompt_tokens;
            steady_hit += u.cached_tokens;
        }
        println!(
            "{:<6} {:<30} {:>10} {:>10} {:>10} {:>8.1}%",
            label,
            desc,
            u.prompt_tokens,
            u.cached_tokens,
            u.cache_miss_tokens(),
            u.cache_hit_rate() * 100.0
        );
    }

    let overall_rate = if total_prompt == 0 {
        0.0
    } else {
        (total_hit as f64) / (total_prompt as f64) * 100.0
    };
    let steady_rate = if steady_prompt == 0 {
        0.0
    } else {
        (steady_hit as f64) / (steady_prompt as f64) * 100.0
    };
    println!("-----------------------------------------------------------------------------");
    println!(
        "TOTAL (T1..T5): prompt={total_prompt}, hit={total_hit}, miss={}, hit_rate={overall_rate:.1}%",
        total_prompt.saturating_sub(total_hit)
    );
    println!(
        "STEADY (T2..T5, excl. cold T1): prompt={steady_prompt}, hit={steady_hit}, miss={}, hit_rate={steady_rate:.1}%",
        steady_prompt.saturating_sub(steady_hit)
    );

    let _ = fs::remove_dir_all(&ws_dir);
}

struct RecordingModel {
    window: usize,
    seen_requests: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl Model for RecordingModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.seen_requests.lock().unwrap().push(messages.to_vec());
        Ok(ModelOutput::text("ok").with_usage(TokenUsage {
            prompt_tokens: 1000,
            cached_tokens: 900,
            completion_tokens: 10,
        }))
    }

    fn context_window(&self) -> Option<usize> {
        Some(self.window)
    }

    fn model_label(&self) -> Option<(String, String)> {
        Some(("deepseek".into(), "deepseek-chat".into()))
    }
}

#[test]
fn parses_deepseek_and_openai_cache_usage_and_emits_prompt_cache_key() {
    let ds_raw = r#"{
        "choices": [{"message": {"role": "assistant", "content": "hi"}}],
        "usage": {
            "prompt_tokens": 2000,
            "completion_tokens": 25,
            "prompt_cache_hit_tokens": 1792,
            "prompt_cache_miss_tokens": 208,
            "prompt_tokens_details": {"cached_tokens": 1792}
        }
    }"#;
    let ds_out = parse_openai_response(ds_raw).unwrap();
    let ds_usage = ds_out.usage.expect("DeepSeek usage parsed");
    assert_eq!(ds_usage.prompt_tokens, 2000);
    assert_eq!(ds_usage.cached_tokens, 1792);
    assert_eq!(ds_usage.cache_miss_tokens(), 208);
    assert!((ds_usage.cache_hit_rate() - 0.896).abs() < 1e-6);

    let oai_raw = r#"{
        "choices": [{"message": {"role": "assistant", "content": "hi"}}],
        "usage": {
            "prompt_tokens": 4000,
            "completion_tokens": 40,
            "prompt_tokens_details": {"cached_tokens": 3584}
        }
    }"#;
    let oai_out = parse_openai_response(oai_raw).unwrap();
    let oai_usage = oai_out.usage.expect("OpenAI usage parsed");
    assert_eq!(oai_usage.cached_tokens, 3584);
    assert_eq!(oai_usage.cache_miss_tokens(), 416);

    let req = build_openai_request_with_options(
        "gpt-4o",
        &[Message::user("hello")],
        &[],
        Some(64),
        Some("sess-42"),
    );
    assert_eq!(req["prompt_cache_key"].as_str(), Some("sess-42"));
    assert_eq!(req["max_tokens"].as_u64(), Some(64));
}

#[test]
fn prompt_prefix_stays_byte_identical_across_turns_and_skill_pinning() {
    let ws_dir = temp_dir("athena_prefix_stable");
    fs::create_dir_all(ws_dir.join(".athena/skills/rust-review")).unwrap();
    fs::write(
        ws_dir.join(".athena/skills/rust-review/SKILL.md"),
        "---\nname: rust-review\ndescription: Rust checklist\n---\nAvoid unwrap in prod.",
    )
    .unwrap();

    let skills = SkillRegistry::with_roots(vec![ws_dir.join(".athena/skills")], Vec::new());
    let mut history = ConversationHistory::with_store(
        "sess-prefix",
        "You are Athena.",
        Box::new(InMemoryStore::new()),
    );
    // Seed Turn 1 with a 6KB tool output (larger than micro_prune_tool_chars=1200).
    let big_output = synthetic_rust_file("engine.rs", 25);
    assert!(big_output.len() > 3000);
    history
        .append_message(Message::user("Read engine.rs"), "deepseek", "deepseek-chat")
        .unwrap();
    history
        .append_message(
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    args: r#"{"path":"engine.rs"}"#.into(),
                }],
            ),
            "deepseek",
            "deepseek-chat",
        )
        .unwrap();
    history
        .append_message(
            Message::tool_result(&ToolResult {
                call_id: "c1".into(),
                name: "read_file".into(),
                output: big_output,
                is_error: false,
            }),
            "deepseek",
            "deepseek-chat",
        )
        .unwrap();
    history
        .append_message(
            Message::assistant("Loaded engine.rs", vec![]),
            "deepseek",
            "deepseek-chat",
        )
        .unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut agent = Agent::with_history(
        RecordingModel {
            window: 64_000,
            seen_requests: Arc::clone(&seen),
        },
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "You are Athena.".into(),
            max_steps: 4,
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
        history,
        None,
    )
    .with_skills(skills)
    .with_compaction_config(CompactionConfig::default());

    // T1..T5: including crossing keep_turns=2 (T3), pinning a skill (T4), and unpinning (T5).
    agent.prompt("T1").unwrap();
    agent.prompt("T2").unwrap();
    agent.prompt("T3").unwrap();
    agent.activate_skill("rust-review").unwrap();
    agent.prompt("T4").unwrap();
    agent.deactivate_skill("rust-review");
    agent.prompt("T5").unwrap();

    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 5);

    // Every single turn's prefix must be 100% byte-for-byte identical to the prior turn!
    for i in 1..reqs.len() {
        let prev = &reqs[i - 1];
        let curr = &reqs[i];
        assert!(curr.len() > prev.len());
        assert_eq!(
            &curr[..prev.len()],
            prev.as_slice(),
            "turn {} mutated prior prefix from turn {}",
            i + 1,
            i
        );
    }

    // Skill body is present in T4 via append-only message without mutating System Prompt.
    assert_eq!(reqs[0][0], reqs[3][0]);
    assert!(
        reqs[3]
            .iter()
            .skip(1)
            .any(|m| m.role == Role::User && m.content.contains("Avoid unwrap in prod."))
    );

    // Cumulative usage accounting tracked all 5 turns.
    let total = agent.session_usage();
    assert_eq!(total.prompt_tokens, 5000);
    assert_eq!(total.cached_tokens, 4500);
    assert!((total.cache_hit_rate() - 0.90).abs() < 1e-6);

    let _ = fs::remove_dir_all(&ws_dir);
}

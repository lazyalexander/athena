use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, AgentEvent, ApprovalDecision, FnTool, Message, Model, ModelOutput,
    PermissionMode, Role, StopReason, SubagentConfig, SubagentModelFactory, TokenUsage, ToolCall,
    ToolRegistry, ToolSpec, Workspace, register_subagent_tool,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type CapturedMessages = Arc<Mutex<Vec<Vec<Message>>>>;
type CapturedTools = Arc<Mutex<Vec<Vec<String>>>>;

struct ScriptedModel {
    queue: VecDeque<ModelOutput>,
    seen_messages: CapturedMessages,
    seen_tools: CapturedTools,
}

impl ScriptedModel {
    fn new(outputs: Vec<ModelOutput>) -> (Self, CapturedMessages) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let model = Self {
            queue: outputs.into(),
            seen_messages: Arc::clone(&seen),
            seen_tools: Arc::new(Mutex::new(Vec::new())),
        };
        (model, seen)
    }

    fn with_tool_capture(outputs: Vec<ModelOutput>) -> (Self, CapturedMessages, CapturedTools) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_tools = Arc::new(Mutex::new(Vec::new()));
        let model = Self {
            queue: outputs.into(),
            seen_messages: Arc::clone(&seen),
            seen_tools: Arc::clone(&seen_tools),
        };
        (model, seen, seen_tools)
    }
}

impl Model for ScriptedModel {
    fn generate(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.seen_messages.lock().unwrap().push(messages.to_vec());
        self.seen_tools
            .lock()
            .unwrap()
            .push(tools.iter().map(|t| t.name.clone()).collect());
        self.queue
            .pop_front()
            .ok_or_else(|| "no scripted output left".to_string())
    }
}

#[test]
fn default_agent_config_raises_max_steps_and_enables_parallel_tools() {
    let cfg = AgentConfig::default();
    assert_eq!(cfg.max_steps, 32);
    assert_eq!(cfg.max_parallel_tools, 4);
}

#[test]
fn parallel_safe_tools_execute_concurrently_and_preserve_order() {
    let barrier = Arc::new(Barrier::new(2));
    let mut tools = ToolRegistry::new();

    let b1 = Arc::clone(&barrier);
    tools.register(
        FnTool::new("ro_a", "read a", move |args| {
            b1.wait();
            Ok(format!("A:{args}"))
        })
        .parallel_safe(),
    );

    let b2 = Arc::clone(&barrier);
    tools.register(
        FnTool::new("ro_b", "read b", move |args| {
            b2.wait();
            Ok(format!("B:{args}"))
        })
        .parallel_safe(),
    );

    let (model, _seen) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![
                ToolCall {
                    id: "c1".into(),
                    name: "ro_a".into(),
                    args: "1".into(),
                },
                ToolCall {
                    id: "c2".into(),
                    name: "ro_b".into(),
                    args: "2".into(),
                },
            ],
        ),
        ModelOutput::text("done"),
    ]);

    let mut agent = Agent::new(model, tools, AgentConfig::default());
    let mut ended_ids = Vec::new();
    let out = agent
        .prompt_with_events("go", |ev| {
            if let AgentEvent::ToolEnd { result, .. } = ev {
                ended_ids.push((result.call_id, result.output));
            }
        })
        .unwrap();

    assert_eq!(out.reply, "done");
    assert_eq!(
        ended_ids,
        vec![
            ("c1".to_string(), "A:1".to_string()),
            ("c2".to_string(), "B:2".to_string()),
        ]
    );
}

#[test]
fn mixed_batch_keeps_order_and_prompts_for_sensitive_tool() {
    let barrier1 = Arc::new(Barrier::new(2));
    let barrier2 = Arc::new(Barrier::new(2));
    let mut tools = ToolRegistry::new();

    let b1 = Arc::clone(&barrier1);
    tools.register(
        FnTool::new("ro_first", "first batch", move |args| {
            b1.wait();
            Ok(format!("r1:{args}"))
        })
        .parallel_safe(),
    );
    let b2 = Arc::clone(&barrier2);
    tools.register(
        FnTool::new("ro_second", "second batch", move |args| {
            b2.wait();
            Ok(format!("r2:{args}"))
        })
        .parallel_safe(),
    );
    tools.register(FnTool::sensitive("write_op", "sensitive", |args| {
        Ok(format!("w:{args}"))
    }));

    let (model, _seen) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![
                ToolCall {
                    id: "1".into(),
                    name: "ro_first".into(),
                    args: "a".into(),
                },
                ToolCall {
                    id: "2".into(),
                    name: "ro_first".into(),
                    args: "b".into(),
                },
                ToolCall {
                    id: "3".into(),
                    name: "write_op".into(),
                    args: "x".into(),
                },
                ToolCall {
                    id: "4".into(),
                    name: "ro_second".into(),
                    args: "c".into(),
                },
                ToolCall {
                    id: "5".into(),
                    name: "ro_second".into(),
                    args: "d".into(),
                },
            ],
        ),
        ModelOutput::text("all done"),
    ]);

    let mut agent = Agent::new(
        model,
        tools,
        AgentConfig {
            permission_mode: PermissionMode::WhenNecessary,
            ..AgentConfig::default()
        },
    );
    let mut prompted = Vec::new();
    let mut ended = Vec::new();
    let mut gate = |_step: usize, _id: &str, call: &ToolCall, _reason: &str| {
        prompted.push(call.id.clone());
        ApprovalDecision::Allow
    };
    let out = agent
        .prompt_with_gate(
            "run mixed",
            |ev| {
                if let AgentEvent::ToolEnd { result, .. } = ev {
                    ended.push((result.call_id, result.output));
                }
            },
            &mut gate,
        )
        .unwrap();

    assert_eq!(out.reply, "all done");
    assert_eq!(prompted, vec!["3".to_string()]);
    assert_eq!(
        ended,
        vec![
            ("1".into(), "r1:a".into()),
            ("2".into(), "r1:b".into()),
            ("3".into(), "w:x".into()),
            ("4".into(), "r2:c".into()),
            ("5".into(), "r2:d".into()),
        ]
    );
}

#[test]
fn non_parallel_safe_tools_remain_sequential() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let mut tools = ToolRegistry::new();

    let a = Arc::clone(&active);
    let m = Arc::clone(&max_seen);
    tools.register(FnTool::new("seq_tool", "non-parallel", move |args| {
        let now = a.fetch_add(1, Ordering::SeqCst) + 1;
        m.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(20));
        a.fetch_sub(1, Ordering::SeqCst);
        Ok(format!("seq:{args}"))
    }));

    let (model, _seen) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![
                ToolCall {
                    id: "s1".into(),
                    name: "seq_tool".into(),
                    args: "1".into(),
                },
                ToolCall {
                    id: "s2".into(),
                    name: "seq_tool".into(),
                    args: "2".into(),
                },
            ],
        ),
        ModelOutput::text("done"),
    ]);

    let mut agent = Agent::new(model, tools, AgentConfig::default());
    let out = agent.prompt_with_events("go", |_| {}).unwrap();
    assert_eq!(out.reply, "done");
    assert_eq!(max_seen.load(Ordering::SeqCst), 1);
}

#[test]
fn spawn_subagent_is_isolated_readonly_and_does_not_pollute_parent_history() {
    let dir = TempDir::new("athena_subagent_ro");
    fs::write(dir.0.join("secret_note.txt"), "needle-42\n").unwrap();
    let ws = Workspace::open("ws-test", &dir.0).unwrap();

    let (child_model, _child_msgs, child_tools) = ScriptedModel::with_tool_capture(vec![
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "child_1".into(),
                name: "read_file".into(),
                args: r#"{"path":"secret_note.txt"}"#.into(),
            }],
        ),
        ModelOutput::text("Found needle-42 in secret_note.txt")
            .with_usage(TokenUsage {
                prompt_tokens: 100,
                cached_tokens: 0,
                completion_tokens: 20,
            }),
    ]);

    let child_slot = Arc::new(Mutex::new(Some(Box::new(child_model) as Box<dyn Model + Send>)));
    let factory: SubagentModelFactory = {
        let slot = Arc::clone(&child_slot);
        Arc::new(move |_p, _m| {
            slot.lock()
                .unwrap()
                .take()
                .ok_or_else(|| "child model already consumed".to_string())
        })
    };

    let mut parent_tools = ToolRegistry::new();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    register_subagent_tool(
        &mut parent_tools,
        ws,
        factory,
        None,
        None,
        None,
        cancel_flag,
        SubagentConfig::default(),
    );

    let (parent_model, parent_msgs) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "p1".into(),
                name: "spawn_subagent".into(),
                args: r#"{"task":"Find the needle value in secret_note.txt"}"#.into(),
            }],
        ),
        ModelOutput::text("Subagent reported needle-42."),
    ]);

    let mut parent = Agent::new(parent_model, parent_tools, AgentConfig::default());
    let out = parent.prompt_with_events("investigate", |_| {}).unwrap();
    assert_eq!(out.reply, "Subagent reported needle-42.");
    assert_eq!(out.stop_reason, StopReason::FinalAnswer);

    let exposed = child_tools.lock().unwrap();
    assert!(!exposed.is_empty());
    let names = &exposed[0];
    assert!(names.contains(&"read_file".to_string()));
    assert!(names.contains(&"grep_files".to_string()));
    assert!(names.contains(&"find_files".to_string()));
    assert!(names.contains(&"list_files".to_string()));
    for forbidden in [
        "write_file",
        "edit_file",
        "edit_file_hunks",
        "delete_file",
        "run_command",
        "spawn_subagent",
    ] {
        assert!(
            !names.iter().any(|n| n == forbidden),
            "forbidden tool exposed to subagent: {forbidden}"
        );
    }

    // Parent history only sees the summary tool result, not the child's intermediate read_file call.
    let p_msgs = parent_msgs.lock().unwrap();
    assert_eq!(p_msgs.len(), 2);
    let tool_msgs: Vec<&Message> = p_msgs[1].iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(tool_msgs.len(), 1);
    assert!(tool_msgs[0].content.contains("Found needle-42 in secret_note.txt"));
    assert!(tool_msgs[0].content.contains("[subagent: steps=2, stop=final_answer"));
    assert!(!tool_msgs[0].content.contains("child_1"));
}

#[test]
fn spawn_subagent_aborts_when_parent_cancel_flag_is_set() {
    let dir = TempDir::new("athena_subagent_cancel");
    let ws = Workspace::open("ws-test", &dir.0).unwrap();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_in_child = Arc::clone(&cancel_flag);

    struct CancellingChildModel(Arc<AtomicBool>);
    impl Model for CancellingChildModel {
        fn generate(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolSpec],
        ) -> Result<ModelOutput, String> {
            self.0.store(true, Ordering::SeqCst);
            Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: "c1".into(),
                    name: "list_files".into(),
                    args: "{}".into(),
                }],
            ))
        }
    }

    let factory: SubagentModelFactory = Arc::new(move |_p, _m| {
        Ok(Box::new(CancellingChildModel(Arc::clone(&cancel_in_child))))
    });

    let mut parent_tools = ToolRegistry::new();
    register_subagent_tool(
        &mut parent_tools,
        ws,
        factory,
        None,
        None,
        None,
        cancel_flag,
        SubagentConfig::default(),
    );

    let res = parent_tools.execute(&ToolCall {
        id: "p1".into(),
        name: "spawn_subagent".into(),
        args: r#"{"task":"Scan workspace"}"#.into(),
    });
    assert!(res.is_error);
    assert!(res.output.contains("subagent interrupted"));
}

#[test]
fn two_spawn_subagent_calls_execute_in_parallel() {
    let dir = TempDir::new("athena_subagent_parallel");
    let ws = Workspace::open("ws-test", &dir.0).unwrap();
    let barrier = Arc::new(Barrier::new(2));

    struct BarrierChildModel {
        barrier: Arc<Barrier>,
        label: String,
    }
    impl Model for BarrierChildModel {
        fn generate(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolSpec],
        ) -> Result<ModelOutput, String> {
            self.barrier.wait();
            Ok(ModelOutput::text(format!("summary from {}", self.label)))
        }
    }

    let seq = Arc::new(AtomicUsize::new(0));
    let factory: SubagentModelFactory = {
        let barrier = Arc::clone(&barrier);
        let seq = Arc::clone(&seq);
        Arc::new(move |_p, _m| {
            let n = seq.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(Box::new(BarrierChildModel {
                barrier: Arc::clone(&barrier),
                label: format!("child-{n}"),
            }))
        })
    };

    let mut parent_tools = ToolRegistry::new();
    register_subagent_tool(
        &mut parent_tools,
        ws,
        factory,
        None,
        None,
        None,
        Arc::new(AtomicBool::new(false)),
        SubagentConfig::default(),
    );

    let (parent_model, _seen) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![
                ToolCall {
                    id: "sub1".into(),
                    name: "spawn_subagent".into(),
                    args: r#"{"task":"Task 1"}"#.into(),
                },
                ToolCall {
                    id: "sub2".into(),
                    name: "spawn_subagent".into(),
                    args: r#"{"task":"Task 2"}"#.into(),
                },
            ],
        ),
        ModelOutput::text("merged"),
    ]);

    let mut parent = Agent::new(parent_model, parent_tools, AgentConfig::default());
    let mut results = Vec::new();
    let out = parent
        .prompt_with_events("parallel subagents", |ev| {
            if let AgentEvent::ToolEnd { result, .. } = ev {
                results.push((result.call_id, result.output, result.is_error));
            }
        })
        .unwrap();

    assert_eq!(out.reply, "merged");
    assert_eq!(results.len(), 2);
    assert!(!results[0].2);
    assert!(!results[1].2);
    assert_eq!(results[0].0, "sub1");
    assert_eq!(results[1].0, "sub2");
}

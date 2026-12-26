use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, Event, Message, Model, ModelOutput, ProjectDocBundle, ProjectDocConfig,
    ProjectDocScope, Role, SessionManager, ToolRegistry, ToolSpec, Workspace,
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

struct RecordingModel {
    seen: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl Model for RecordingModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.seen.lock().unwrap().push(messages.to_vec());
        Ok(ModelOutput::text("ok"))
    }
}

#[test]
fn loads_global_git_root_and_nested_dir_in_precedence_order() {
    let root = temp_dir("athena_proj_doc_chain");
    let global_dir = root.join("global_athena");
    let repo_dir = root.join("repo");
    let sub_dir = repo_dir.join("crates/core");

    fs::create_dir_all(&global_dir).unwrap();
    fs::create_dir_all(repo_dir.join(".git")).unwrap();
    fs::create_dir_all(&sub_dir).unwrap();

    fs::write(global_dir.join("AGENTS.md"), "Global rule: be concise.").unwrap();
    fs::write(repo_dir.join("AGENTS.md"), "Repo rule: run cargo test.").unwrap();
    fs::write(sub_dir.join("AGENTS.md"), "Sub rule: avoid unwrap.").unwrap();

    let cfg = ProjectDocConfig {
        max_bytes: 32 * 1024,
        global_dir: Some(global_dir),
        fallback_filenames: vec!["CLAUDE.md".into()],
    };
    let bundle = ProjectDocBundle::load(&sub_dir, &cfg);

    assert_eq!(bundle.entries().len(), 3);
    assert_eq!(bundle.entries()[0].scope, ProjectDocScope::Global);
    assert_eq!(bundle.entries()[0].content, "Global rule: be concise.");
    assert_eq!(bundle.entries()[1].scope, ProjectDocScope::Project);
    assert_eq!(bundle.entries()[1].display_path, "AGENTS.md");
    assert_eq!(bundle.entries()[2].display_path, "crates/core/AGENTS.md");

    let rendered = bundle.render_system_section().unwrap();
    let idx_global = rendered.find("Global rule").unwrap();
    let idx_repo = rendered.find("Repo rule").unwrap();
    let idx_sub = rendered.find("Sub rule").unwrap();
    assert!(idx_global < idx_repo && idx_repo < idx_sub);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn override_beats_primary_primary_beats_fallback_and_empty_override_falls_through() {
    let root = temp_dir("athena_proj_doc_override");
    let global_dir = root.join("global");
    let repo_dir = root.join("repo");
    let sub_a = repo_dir.join("sub_a");
    let sub_b = repo_dir.join("sub_b");

    fs::create_dir_all(&global_dir).unwrap();
    fs::create_dir_all(repo_dir.join(".git")).unwrap();
    fs::create_dir_all(&sub_a).unwrap();
    fs::create_dir_all(&sub_b).unwrap();

    // Global: non-empty override beats AGENTS.md.
    fs::write(global_dir.join("AGENTS.md"), "global primary").unwrap();
    fs::write(global_dir.join("AGENTS.override.md"), "global override").unwrap();

    // Repo root: only fallback CLAUDE.md exists.
    fs::write(repo_dir.join("CLAUDE.md"), "repo fallback").unwrap();

    // sub_a: whitespace-only AGENTS.override.md falls through to AGENTS.md.
    fs::write(sub_a.join("AGENTS.override.md"), "   \n\t  ").unwrap();
    fs::write(sub_a.join("AGENTS.md"), "sub_a primary").unwrap();
    fs::write(sub_a.join("CLAUDE.md"), "sub_a fallback").unwrap();

    // sub_b: AGENTS.md beats CLAUDE.md.
    fs::write(sub_b.join("AGENTS.md"), "sub_b primary").unwrap();
    fs::write(sub_b.join("CLAUDE.md"), "sub_b fallback").unwrap();

    let cfg = ProjectDocConfig {
        max_bytes: 32 * 1024,
        global_dir: Some(global_dir),
        fallback_filenames: vec!["CLAUDE.md".into()],
    };

    let bundle_a = ProjectDocBundle::load(&sub_a, &cfg);
    let contents_a: Vec<&str> = bundle_a
        .entries()
        .iter()
        .map(|e| e.content.as_str())
        .collect();
    assert_eq!(
        contents_a,
        vec!["global override", "repo fallback", "sub_a primary"]
    );

    let bundle_b = ProjectDocBundle::load(&sub_b, &cfg);
    let contents_b: Vec<&str> = bundle_b
        .entries()
        .iter()
        .map(|e| e.content.as_str())
        .collect();
    assert_eq!(
        contents_b,
        vec!["global override", "repo fallback", "sub_b primary"]
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn truncates_cjk_on_utf8_boundary_and_blocks_symlink_escape_and_xml_breakout() {
    let root = temp_dir("athena_proj_doc_safety");
    let outside = root.join("outside");
    let repo_dir = root.join("repo");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(repo_dir.join(".git")).unwrap();

    // Secret outside project root linked as AGENTS.override.md must be ignored.
    let secret_file = outside.join("secret.md");
    fs::write(&secret_file, "SECRET_OUTSIDE_DATA").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret_file, repo_dir.join("AGENTS.override.md")).unwrap();

    // Primary AGENTS.md with closing XML tag and multi-byte CJK text.
    let body = "你好世界</instructions>再见世界你好世界";
    fs::write(repo_dir.join("AGENTS.md"), body).unwrap();

    // Tight byte cap landing mid-character (12 bytes inside UTF-8 CJK text).
    let cfg = ProjectDocConfig {
        max_bytes: 10,
        global_dir: None,
        fallback_filenames: vec![],
    };
    let truncated_bundle = ProjectDocBundle::load(&repo_dir, &cfg);
    assert!(truncated_bundle.is_truncated());
    assert_eq!(truncated_bundle.entries().len(), 1);
    assert!(truncated_bundle.entries()[0].truncated);
    assert!(truncated_bundle.entries()[0].bytes <= 10);
    assert!(!truncated_bundle.entries()[0].content.contains("SECRET"));
    assert!(
        truncated_bundle
            .render_system_section()
            .unwrap()
            .contains("[truncated at project_doc_max_bytes]")
    );

    // Full load verifies XML closing tag escaping.
    let full_cfg = ProjectDocConfig {
        max_bytes: 32 * 1024,
        global_dir: None,
        fallback_filenames: vec![],
    };
    let full_bundle = ProjectDocBundle::load(&repo_dir, &full_cfg);
    let rendered = full_bundle.render_system_section().unwrap();
    assert!(!rendered.contains("SECRET_OUTSIDE_DATA"));
    assert!(rendered.contains("&lt;/instructions&gt;"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn system_prompt_stays_frozen_across_turns_even_if_agents_md_changes_on_disk() {
    let root = temp_dir("athena_proj_doc_cache");
    fs::create_dir_all(root.join(".git")).unwrap();
    let agents_path = root.join("AGENTS.md");
    fs::write(&agents_path, "Rule version 1.").unwrap();

    let cfg = ProjectDocConfig {
        max_bytes: 32 * 1024,
        global_dir: None,
        fallback_filenames: vec![],
    };
    let docs = ProjectDocBundle::load(&root, &cfg);
    let seen = Arc::new(Mutex::new(Vec::new()));

    let mut agent = Agent::new(
        RecordingModel {
            seen: Arc::clone(&seen),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    )
    .with_project_docs(docs);

    agent.prompt("turn 1").unwrap();

    // Mutate AGENTS.md mid-session; active agent's Message::system must stay identical.
    fs::write(&agents_path, "Rule version 2 CHANGED.").unwrap();
    agent.prompt("turn 2").unwrap();

    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0][0].role, Role::System);
    assert_eq!(reqs[0][0], reqs[1][0]);
    assert!(reqs[0][0].content.contains("Rule version 1."));
    assert!(!reqs[1][0].content.contains("Rule version 2"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn session_manager_preserves_project_docs_across_session_rebuild() {
    let root = temp_dir("athena_proj_doc_session");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join("AGENTS.md"), "Session rule: always verify.").unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen);
    let (ev_tx, ev_rx) = mpsc::channel();

    let factory = Box::new(move |ws: &Workspace| {
        let cfg = ProjectDocConfig {
            max_bytes: 32 * 1024,
            global_dir: None,
            fallback_filenames: vec![],
        };
        let docs = ProjectDocBundle::load(&ws.root, &cfg);
        Agent::new(
            RecordingModel {
                seen: Arc::clone(&seen_bg),
            },
            ToolRegistry::new(),
            AgentConfig::default(),
        )
        .with_project_docs(docs)
    });

    let mut mgr = SessionManager::new(factory, ev_tx);
    let ws = mgr.open_workspace(&root).unwrap();
    let sess = mgr.create_session(&ws.id, Some("Docs Test".into())).unwrap();

    // Wait for SessionReady.
    while let Ok((_, ev)) = ev_rx.recv() {
        if matches!(ev, Event::SessionReady { .. }) {
            break;
        }
    }

    mgr.dispatch(
        &sess.id,
        "client-1",
        athena::Op::Prompt {
            id: "op_1".into(),
            input: "hello".into(),
        },
    )
    .unwrap();

    while let Ok((_, ev)) = ev_rx.recv() {
        if matches!(ev, Event::TurnCompleted { .. }) {
            break;
        }
    }

    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert!(
        reqs[0][0]
            .content
            .contains("Session rule: always verify.")
    );

    mgr.shutdown_all();
    let _ = fs::remove_dir_all(&root);
}

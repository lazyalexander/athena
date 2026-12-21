use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use athena::{
    SandboxMode, SandboxPolicy, ToolCall, ToolRegistry, ToolRisk, Workspace,
    register_workspace_tools_with_sandbox,
};

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn exec(tools: &ToolRegistry, name: &str, args: &str) -> Result<String, String> {
    let res = tools.execute(&ToolCall {
        id: "call_test".into(),
        name: name.into(),
        args: args.into(),
    });
    if res.is_error {
        Err(res.output)
    } else {
        Ok(res.output)
    }
}

#[test]
fn read_file_supports_line_ranges_and_preserves_raw_full_read() {
    let dir = temp_dir("athena_read_lines");
    fs::write(
        dir.join("sample.txt"),
        "line one\nline two\nline three\nline four\n",
    )
    .unwrap();
    fs::write(dir.join("empty.txt"), "").unwrap();

    let ws = Workspace::open("ws", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_sandbox(&mut tools, ws, None);

    // Full read stays raw without headers.
    let full = exec(&tools, "read_file", r#"{"path":"sample.txt"}"#).unwrap();
    assert_eq!(full, "line one\nline two\nline three\nline four\n");

    // Line-sliced read includes range header and L{n}: prefixes.
    let sliced = exec(
        &tools,
        "read_file",
        r#"{"path":"sample.txt","start_line":2,"end_line":3}"#,
    )
    .unwrap();
    assert!(sliced.starts_with("[lines 2..3 of 4]\n"));
    assert!(sliced.contains("L2: line two"));
    assert!(sliced.contains("L3: line three"));
    assert!(!sliced.contains("L1:"));
    assert!(!sliced.contains("L4:"));

    // Out-of-bounds start_line returns clear error.
    let oob = exec(
        &tools,
        "read_file",
        r#"{"path":"sample.txt","start_line":99}"#,
    )
    .unwrap_err();
    assert!(oob.contains("exceeds total lines"));

    let empty = exec(
        &tools,
        "read_file",
        r#"{"path":"empty.txt","start_line":1}"#,
    )
    .unwrap();
    assert_eq!(empty, "(empty file)");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edit_file_enforces_unique_match_replace_all_and_guards() {
    let dir = temp_dir("athena_edit_tool");
    fs::create_dir_all(dir.join(".git/hooks")).unwrap();
    fs::write(dir.join(".git/config"), "[core]\n").unwrap();
    fs::write(
        dir.join("code.rs"),
        "fn alpha() {}\nfn beta() {}\nfn alpha_2() {}\n",
    )
    .unwrap();

    let ws = Workspace::open("ws", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_sandbox(&mut tools, ws, None);

    // Non-unique match rejected unless replace_all is true.
    let dup_err = exec(
        &tools,
        "edit_file",
        r#"{"path":"code.rs","old_text":"alpha","new_text":"omega"}"#,
    )
    .unwrap_err();
    assert!(dup_err.contains("matched 2 locations"));

    // Unique match succeeds.
    let ok = exec(
        &tools,
        "edit_file",
        r#"{"path":"code.rs","old_text":"fn beta() {}","new_text":"fn gamma() {}"}"#,
    )
    .unwrap();
    assert!(ok.contains("replaced 1 occurrence(s)"));
    assert!(
        fs::read_to_string(dir.join("code.rs"))
            .unwrap()
            .contains("fn gamma() {}")
    );

    // replace_all replaces every occurrence.
    let all = exec(
        &tools,
        "edit_file",
        r#"{"path":"code.rs","old_text":"alpha","new_text":"delta","replace_all":true}"#,
    )
    .unwrap();
    assert!(all.contains("replaced 2 occurrence(s)"));
    let updated = fs::read_to_string(dir.join("code.rs")).unwrap();
    assert!(!updated.contains("alpha"));
    assert!(updated.contains("fn delta()"));
    assert!(updated.contains("fn delta_2()"));

    // Missing text rejected.
    assert!(
        exec(
            &tools,
            "edit_file",
            r#"{"path":"code.rs","old_text":"nonexistent","new_text":"x"}"#,
        )
        .is_err()
    );

    // Protected path rejected (including case-insensitive variant).
    assert!(
        exec(
            &tools,
            "edit_file",
            r#"{"path":".GIT/config","old_text":"[core]","new_text":"[pwn]"}"#,
        )
        .is_err()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn delete_file_removes_regular_file_and_blocks_dirs_symlinks_and_protected() {
    let dir = temp_dir("athena_delete_tool");
    fs::create_dir_all(dir.join("subdir")).unwrap();
    fs::create_dir_all(dir.join(".athena/sessions")).unwrap();
    fs::write(dir.join("temp.txt"), "bye").unwrap();
    fs::write(dir.join(".athena/sessions/s1.jsonl"), "{}\n").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("temp.txt"), dir.join("link.txt")).unwrap();

    let ws = Workspace::open("ws", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_sandbox(&mut tools, ws, None);

    // Directories cannot be deleted.
    assert!(exec(&tools, "delete_file", r#"{"path":"subdir"}"#).is_err());
    assert!(dir.join("subdir").is_dir());

    // Protected session files cannot be deleted.
    assert!(
        exec(
            &tools,
            "delete_file",
            r#"{"path":".athena/sessions/s1.jsonl"}"#
        )
        .is_err()
    );
    assert!(dir.join(".athena/sessions/s1.jsonl").exists());

    // Symlinks cannot be deleted via delete_file (and target remains intact).
    #[cfg(unix)]
    {
        assert!(exec(&tools, "delete_file", r#"{"path":"link.txt"}"#).is_err());
        assert!(dir.join("temp.txt").exists());
    }

    // Regular file deletes cleanly.
    let res = exec(&tools, "delete_file", r#"{"path":"temp.txt"}"#).unwrap();
    assert!(res.contains("deleted temp.txt"));
    assert!(!dir.join("temp.txt").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn find_files_and_grep_files_search_workspace_safely() {
    let dir = temp_dir("athena_search_tools");
    fs::create_dir_all(dir.join("src/nested")).unwrap();
    fs::create_dir_all(dir.join("target/debug")).unwrap();
    fs::create_dir_all(dir.join(".git")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn AthenaCore() {}\n").unwrap();
    fs::write(
        dir.join("src/nested/mod.rs"),
        "// athena helper\nfn run() {}\n",
    )
    .unwrap();
    fs::write(dir.join("README.md"), "# Athena\nDocs here.\n").unwrap();
    fs::write(dir.join("target/debug/skip.rs"), "Athena skipped\n").unwrap();
    fs::write(dir.join("bin.dat"), b"\x00\x01Athena\x00binary").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("src"), dir.join("src/nested/loop")).unwrap();

    let ws = Workspace::open("ws", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_sandbox(&mut tools, ws, None);

    // find_files with glob `*.rs` finds Rust files and skips target/ and symlink loops.
    let found = exec(&tools, "find_files", r#"{"pattern":"*.rs"}"#).unwrap();
    assert!(found.contains("src/lib.rs"));
    assert!(found.contains("src/nested/mod.rs"));
    assert!(!found.contains("target/debug/skip.rs"));
    assert!(!found.contains("README.md"));

    // grep_files case-sensitive vs case-insensitive + file_pattern + skips binary.
    let grep_cs = exec(
        &tools,
        "grep_files",
        r#"{"query":"Athena","case_sensitive":true}"#,
    )
    .unwrap();
    assert!(grep_cs.contains("src/lib.rs:1:"));
    assert!(grep_cs.contains("README.md:1:"));
    assert!(!grep_cs.contains("src/nested/mod.rs"));
    assert!(!grep_cs.contains("bin.dat"));
    assert!(!grep_cs.contains("target/"));

    let grep_ci = exec(
        &tools,
        "grep_files",
        r#"{"query":"athena","file_pattern":"*.rs","case_sensitive":false}"#,
    )
    .unwrap();
    assert!(grep_ci.contains("src/lib.rs:1:"));
    assert!(grep_ci.contains("src/nested/mod.rs:1:"));
    assert!(!grep_ci.contains("README.md"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mutating_workspace_tools_obey_dynamic_read_only_sandbox_policy() {
    let dir = temp_dir("athena_ws_ro_sb");
    fs::write(dir.join("a.txt"), "hello world\n").unwrap();

    let policy = SandboxPolicy::for_workspace(&dir).shared();
    let ws = Workspace::open("ws", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_sandbox(&mut tools, ws, Some(policy.clone()));

    // Verify risk levels: search/read are ReadOnly, mutations are Sensitive.
    assert_eq!(tools.risk_of("find_files"), ToolRisk::ReadOnly);
    assert_eq!(tools.risk_of("grep_files"), ToolRisk::ReadOnly);
    assert_eq!(tools.risk_of("read_file"), ToolRisk::ReadOnly);
    assert_eq!(tools.risk_of("edit_file"), ToolRisk::Sensitive);
    assert_eq!(tools.risk_of("delete_file"), ToolRisk::Sensitive);
    assert_eq!(tools.risk_of("write_file"), ToolRisk::Sensitive);

    // Switch sandbox to ReadOnly -> write_file, edit_file, delete_file must all fail.
    policy.lock().unwrap().mode = SandboxMode::ReadOnly;
    assert!(
        exec(&tools, "write_file", r#"{"path":"b.txt","content":"nope"}"#)
            .unwrap_err()
            .contains("read_only")
    );
    assert!(
        exec(
            &tools,
            "edit_file",
            r#"{"path":"a.txt","old_text":"hello","new_text":"bye"}"#,
        )
        .unwrap_err()
        .contains("read_only")
    );
    assert!(
        exec(&tools, "delete_file", r#"{"path":"a.txt"}"#)
            .unwrap_err()
            .contains("read_only")
    );
    assert!(dir.join("a.txt").exists());
    assert!(!dir.join("b.txt").exists());

    // Read-only tools still work cleanly under ReadOnly sandbox.
    assert!(exec(&tools, "grep_files", r#"{"query":"hello"}"#).is_ok());
    assert!(exec(&tools, "find_files", r#"{"pattern":"*.txt"}"#).is_ok());

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn delete_file_blocks_lexically_indirect_symlink_paths() {
    let dir = temp_dir("athena_del_norm_link");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("real.txt"), "keep me").unwrap();
    std::os::unix::fs::symlink(dir.join("real.txt"), dir.join("link.txt")).unwrap();

    let ws = Workspace::open("ws", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_sandbox(&mut tools, ws, None);

    assert!(exec(&tools, "delete_file", r#"{"path":"sub/../link.txt"}"#).is_err());
    assert!(dir.join("real.txt").exists());
    assert!(dir.join("link.txt").symlink_metadata().is_ok());

    let _ = fs::remove_dir_all(&dir);
}

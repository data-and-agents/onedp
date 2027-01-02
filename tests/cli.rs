use serde_json::Value;
use std::{
    fs::{self, File},
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_onedp"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn run(root: &Path, args: &[&str]) -> String {
    let output = invoke(root, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn fail(root: &Path, args: &[&str], message: &str) {
    let output = invoke(root, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains(message),
        "{args:?}: {stderr}"
    );
}

fn fixture() -> (TempDir, PathBuf) {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("pipeline");
    fs::create_dir(&root).unwrap();
    (scratch, root)
}

// These SQL corruption cases target the row-per-path format explicitly.
fn init_v1(root: &Path) {
    let state = root.join(".onedp");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let db = rusqlite::Connection::open(state.join("history.sqlite3")).unwrap();
    db.execute_batch(
        "PRAGMA user_version=1;
        CREATE TABLE snapshots(id INTEGER PRIMARY KEY,parent INTEGER REFERENCES snapshots(id),created_at INTEGER NOT NULL,message TEXT NOT NULL,run TEXT);
        CREATE TABLE objects(id INTEGER PRIMARY KEY,digest TEXT UNIQUE NOT NULL,content BLOB NOT NULL);
        CREATE TABLE files(snapshot INTEGER NOT NULL REFERENCES snapshots(id),path TEXT NOT NULL,object INTEGER NOT NULL REFERENCES objects(id),size INTEGER NOT NULL,executable INTEGER NOT NULL,PRIMARY KEY(snapshot,path));",
    )
    .unwrap();
    run(root, &["init", "--no-graph"]);
}

fn init_v2(root: &Path) {
    run(root, &["init"]);
    let db = rusqlite::Connection::open(root.join(".onedp/history.sqlite3")).unwrap();
    db.execute_batch("DROP TABLE manifest_roots; DROP TABLE manifest_pages;
        CREATE TABLE files(snapshot INTEGER NOT NULL REFERENCES snapshots(id),
            path TEXT NOT NULL, object INTEGER NOT NULL REFERENCES objects(id),size INTEGER NOT NULL,
            executable INTEGER NOT NULL,PRIMARY KEY(snapshot,path)); PRAGMA user_version=2").unwrap();
}

fn lineage(root: &Path, args: &[&str]) -> Value {
    serde_json::from_str(&run(root, args)).unwrap()
}

#[test]
fn snapshot_diff_and_restore_across_processes() {
    let (scratch, root) = fixture();
    fail(&root, &["status"], "no pipeline found");
    fs::write(root.join(".gitignore"), "keep-this-rule").unwrap();
    run(&root, &["init"]);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","touch unexpected"]}"#,
    )
    .unwrap();
    fs::write(root.join("dependencies.lock"), "old dependency\n").unwrap();
    fs::write(root.join("etl.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(root.join("etl.sh"), fs::Permissions::from_mode(0o755)).unwrap();

    assert!(run(&root, &["status"]).contains("No snapshots"));
    assert_eq!(run(&root, &["snapshot", "-m", "baseline"]), "1\n");
    assert!(!root.join("unexpected").exists());
    assert_eq!(
        root.join(".onedp").metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    run(&root, &["init"]);
    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap(),
        "keep-this-rule\n/.onedp/\n"
    );

    fs::write(root.join("dependencies.lock"), "new dependency\n").unwrap();
    fs::remove_file(root.join("etl.sh")).unwrap();
    fs::write(root.join("new"), []).unwrap();
    assert!(run(&root, &["diff"]).contains("M\t\"dependencies.lock\""));
    assert_eq!(run(&root, &["snapshot"]), "2\n");
    assert!(run(&root, &["status"]).contains("Working tree clean"));
    let diff = run(&root, &["diff", "1", "2"]);
    assert!(diff.contains("M\t\"dependencies.lock\"") && diff.contains("D\t\"etl.sh\""));
    assert!(diff.contains("A\t\"new\""));
    assert!(run(&root, &["log", "-n", "1"]).starts_with("2 "));
    let history = lineage(&root, &["lineage"]);
    assert_eq!(history["snapshot"]["parent"], 1);
    assert_eq!(history["files"]["new"]["size"], 0);

    run(&root, &["restore", "1"]);
    let restored = scratch.path().join("pipeline-restore-1");
    assert_eq!(
        fs::read(restored.join("dependencies.lock")).unwrap(),
        b"old dependency\n"
    );
    assert_eq!(
        fs::read(restored.join("onedp.json")).unwrap(),
        fs::read(root.join("onedp.json")).unwrap()
    );
    assert_eq!(
        restored
            .join("etl.sh")
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::read(root.join("dependencies.lock")).unwrap(),
        b"new dependency\n"
    );

    fail(&root, &["restore", "1"], "already exists");
    fail(
        &root,
        &["restore", "--to", "new-restore"],
        "outside initialized repositories",
    );
    symlink(
        restored.join("missing"),
        scratch.path().join("restore-link"),
    )
    .unwrap();
    fail(
        &root,
        &["restore", "--to", "../restore-link"],
        "already exists",
    );
    assert!(!restored.join("missing").exists());
}

#[test]
fn nearest_pipeline_owns_history_and_excludes_links_and_nested_state() {
    let (scratch, root) = fixture();
    let nested = root.join("nested");
    let deeper = nested.join("subdir");
    let sibling = scratch.path().join("sibling");
    fs::create_dir_all(&deeper).unwrap();
    fs::create_dir(&sibling).unwrap();
    for pipeline in [&root, &nested, &sibling] {
        run(pipeline, &["init"]);
    }
    fs::write(root.join("root.txt"), "parent").unwrap();
    fs::write(deeper.join("nested.txt"), "child").unwrap();
    fs::write(sibling.join("sibling.txt"), "sibling secret").unwrap();
    symlink(&sibling, root.join("sibling-link")).unwrap();
    symlink(sibling.join("sibling.txt"), root.join("file-link")).unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), "private Git settings").unwrap();
    if !root.join(".OnEdP").exists() {
        fs::create_dir(root.join(".OnEdP")).unwrap();
        fs::write(root.join(".OnEdP/content"), "ignore case variants").unwrap();
    }
    assert_eq!(run(&deeper, &["snapshot"]), "1\n");
    assert_eq!(run(&nested, &["snapshot"]), "2\n");
    assert_eq!(run(&root, &["snapshot"]), "1\n");
    assert_eq!(run(&sibling, &["snapshot"]), "1\n");
    let report = lineage(&root, &["lineage"]);
    let files = report["files"].as_object().unwrap();
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        vec![".gitignore", "onedp.json", "root.txt"]
    );
    assert!(lineage(&deeper, &["lineage"])["files"]["subdir/nested.txt"].is_object());

    run(&deeper, &["restore"]);
    let restored = scratch.path().join("nested-restore-2");
    assert_eq!(
        fs::read(restored.join("subdir/nested.txt")).unwrap(),
        b"child"
    );
    assert!(!restored.join("root.txt").exists());
    assert!(!restored.join(".onedp").exists());
    fail(&sibling, &["lineage", "2"], "unknown snapshot 2");

    let broken = root.join("previously-uninitialized");
    fs::create_dir(&broken).unwrap();
    symlink(sibling.join(".onedp"), broken.join(".onedp")).unwrap();
    fail(&broken, &["status"], "private directory");
}

#[test]
fn etl_requires_explicit_execution_and_records_observed_snapshots() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fail(&root, &["run"], "set onedp.json command");
    assert!(run(&root, &["log"]).is_empty());
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","cat input.txt > output.txt"]}"#,
    )
    .unwrap();
    fs::write(root.join("input.txt"), "data").unwrap();
    run(&root, &["diff"]);
    assert!(!root.join("output.txt").exists());
    assert_eq!(run(&root, &["run"]), "Snapshot 2\n");
    assert_eq!(fs::read(root.join("output.txt")).unwrap(), b"data");
    let before = lineage(&root, &["lineage", "1"]);
    let after = lineage(&root, &["lineage"]);
    assert!(before["files"]["output.txt"].is_null());
    assert!(after["files"]["output.txt"].is_object());
    assert_eq!(after["snapshot"]["run"]["before"], 1);
    assert_eq!(after["snapshot"]["run"]["exit_code"], 0);
    assert_eq!(after["snapshot"]["run"]["command"][0], "sh");

    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","exit 7"]}"#,
    )
    .unwrap();
    let failed = invoke(&root, &["run"]);
    assert_eq!(failed.status.code(), Some(7));
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains("before snapshot 3"), "{stderr}");
    assert!(stderr.contains("failed snapshot 4"), "{stderr}");
    let after_fail = lineage(&root, &["lineage", "4"]);
    assert_eq!(
        after_fail["snapshot"]["message"],
        "After ETL (failed, exit 7)"
    );
    assert_eq!(after_fail["snapshot"]["run"]["before"], 3);
    assert_eq!(after_fail["snapshot"]["run"]["exit_code"], 7);
}

#[test]
fn failed_run_preserves_modified_files_and_child_exit_code() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join("data.csv"), "id,val\n1,a\n2,b\n").unwrap();
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","printf 'id,val\n1,a\n' > data.csv && exit 42"]}"#,
    )
    .unwrap();

    let output = invoke(&root, &["run"]);
    assert_eq!(output.status.code(), Some(42));
    let diff = run(&root, &["diff", "1", "2"]);
    assert!(diff.contains("M\t\"data.csv\""), "{diff}");
    let failed = lineage(&root, &["lineage", "2"]);
    assert_eq!(failed["snapshot"]["message"], "After ETL (failed, exit 42)");
    assert_eq!(failed["snapshot"]["run"]["before"], 1);
    assert_eq!(failed["snapshot"]["run"]["exit_code"], 42);
}

#[test]
fn rejected_snapshot_leaves_history_and_catalog_intact() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    run(&root, &["snapshot"]);
    let oversized = root.join("oversized");
    File::create(&oversized)
        .unwrap()
        .set_len((256 << 20) + 1)
        .unwrap();
    fail(&root, &["snapshot"], "storage limit");
    assert_eq!(lineage(&root, &["lineage"])["snapshot"]["id"], 1);
    fs::remove_file(oversized).unwrap();
    assert_eq!(run(&root, &["snapshot"]), "2\n");
}

#[test]
fn concurrent_initializers_converge_and_concurrent_snapshots_form_one_history() {
    let (_scratch, root) = fixture();
    for command in ["init", "snapshot"] {
        std::thread::scope(|workers| {
            let a = workers.spawn(|| run(&root, &[command]));
            let b = workers.spawn(|| run(&root, &[command]));
            a.join().unwrap();
            b.join().unwrap();
        });
    }
    let report = lineage(&root, &["lineage"]);
    assert_eq!(report["snapshot"]["id"], 2);
    assert_eq!(report["snapshot"]["parent"], 1);
    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap(),
        "/.onedp/\n"
    );
}

#[test]
fn incompatible_repositories_keep_their_own_history() {
    let (_scratch, root) = fixture();
    fs::create_dir(root.join("objects")).unwrap();
    fs::write(root.join("catalog.sqlite3"), "legacy catalog sentinel").unwrap();
    fail(&root, &["init"], "incompatible repository format");
    fail(
        &root,
        &["status"],
        "Use a separate directory for onedp history",
    );
    assert!(!root.join(".onedp").exists());
    assert_eq!(
        fs::read(root.join("catalog.sqlite3")).unwrap(),
        b"legacy catalog sentinel"
    );
}

fn corrupt_object(root: &Path, path: &str) {
    use std::os::unix::fs::FileExt;
    let db = rusqlite::Connection::open(root.join(".onedp/history.sqlite3")).unwrap();
    let record = lineage(root, &["lineage", "1"]);
    let digest = record["files"][path]["digest"].as_str().unwrap();
    let (pack, offset): (String, i64) = db
        .query_row(
            "SELECT pack,offset FROM objects WHERE digest=?1",
            [digest],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let offset = u64::try_from(offset).unwrap();
    File::options()
        .write(true)
        .open(root.join(".onedp/packs").join(pack))
        .unwrap()
        .write_all_at(b"x", offset)
        .unwrap();
}

#[test]
fn restore_never_publishes_partial_output_on_corrupt_bytes() {
    let (scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join("data"), b"original").unwrap();
    run(&root, &["snapshot"]);

    corrupt_object(&root, "data");

    fail(&root, &["restore"], "failed verification");
    assert!(!scratch.path().join("pipeline-restore-1").exists());
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 1);
    assert_eq!(fs::read(root.join("data")).unwrap(), b"original");
}

#[test]
fn ordinary_directories_with_legacy_marker_names_are_versioned() {
    let (scratch, root) = fixture();
    run(&root, &["init"]);
    let ordinary = root.join("ordinary");
    fs::create_dir(&ordinary).unwrap();
    let original: [(&str, &[u8]); 3] = [
        ("catalog.sqlite3", b"catalog input\0"),
        ("objects", b"ordinary file\xff"),
        ("payload.csv", b"one,two\r\n"),
    ];
    for (name, bytes) in original {
        fs::write(ordinary.join(name), bytes).unwrap();
    }

    let legacy = root.join("nested-legacy");
    fs::create_dir_all(legacy.join("objects")).unwrap();
    rusqlite::Connection::open(legacy.join("catalog.sqlite3"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE repository (id TEXT PRIMARY KEY, format_version INTEGER NOT NULL);
             INSERT INTO repository VALUES ('nested-legacy', 1);",
        )
        .unwrap();
    fs::write(legacy.join("objects/data"), b"legacy data").unwrap();
    fail(
        &legacy,
        &["status"],
        "Use a separate directory for onedp history",
    );

    let onedp = root.join("nested-onedp");
    fs::create_dir(&onedp).unwrap();
    run(&onedp, &["init"]);
    fs::write(onedp.join("data"), b"onedp data").unwrap();

    let fake = root.join("linked-catalog");
    fs::create_dir_all(fake.join("objects")).unwrap();
    symlink(legacy.join("catalog.sqlite3"), fake.join("catalog.sqlite3")).unwrap();
    fs::write(fake.join("data"), b"ordinary beside link").unwrap();

    let status = run(&ordinary, &["status"]);
    assert!(status.contains("No snapshots"), "{status}");
    for (name, _) in original {
        assert!(
            status.contains(&format!("A\t\"ordinary/{name}\"")),
            "{status}"
        );
    }
    assert_eq!(run(&fake, &["status"]), status);
    assert!(status.contains("A\t\"linked-catalog/data\""));
    assert!(!status.contains("linked-catalog/catalog.sqlite3"));
    assert!(!status.contains("nested-legacy/"));
    assert!(!status.contains("nested-onedp/"));

    assert_eq!(run(&ordinary, &["snapshot"]), "1\n");
    let files = lineage(&root, &["lineage"]);
    for (name, bytes) in original {
        assert_eq!(
            files["files"][format!("ordinary/{name}")]["size"],
            bytes.len()
        );
    }

    fs::write(ordinary.join("payload.csv"), b"changed\n").unwrap();
    let status = run(&ordinary, &["status"]);
    assert!(status.contains("M\t\"ordinary/payload.csv\""), "{status}");
    assert_eq!(run(&root, &["snapshot"]), "2\n");
    run(&root, &["restore", "1"]);
    run(&root, &["restore", "2"]);

    let restored = scratch.path().join("pipeline-restore-1");
    for (name, bytes) in original {
        assert_eq!(
            fs::read(restored.join("ordinary").join(name)).unwrap(),
            bytes
        );
    }
    assert_eq!(
        fs::read(
            scratch
                .path()
                .join("pipeline-restore-2/ordinary/payload.csv")
        )
        .unwrap(),
        b"changed\n"
    );
    assert_eq!(
        fs::read(restored.join("linked-catalog/data")).unwrap(),
        b"ordinary beside link"
    );
    assert!(restored
        .join("linked-catalog/catalog.sqlite3")
        .symlink_metadata()
        .is_err());
    assert!(!restored.join("nested-legacy").exists());
    assert!(!restored.join("nested-onedp").exists());
}

fn graph(root: &Path, args: &[&str]) -> Value {
    let args: Vec<_> = std::iter::once("graph")
        .chain(args.iter().copied())
        .collect();
    lineage(root, &args)
}

fn graph_config(root: &Path, transformations: Value) {
    fs::write(
        root.join("onedp-graph.json"),
        serde_json::json!({
            "datasets": [
                {"id": "demo", "annotations": "instances.json", "images": "images", "transformations": transformations},
                {"id": "control", "annotations": "instances.json", "images": "images"},
            ],
        })
        .to_string(),
    )
    .unwrap();
}

fn graph_instances(root: &Path, image_id: i64) {
    fs::write(
        root.join("instances.json"),
        serde_json::json!({
            "images": [
                {"id": 1, "file_name": "flip.png"},
                {"id": 2, "file_name": "color.png"},
                {"id": 3, "file_name": "control.png"},
            ],
            "categories": [
                {"id": 1, "name": "private category name"},
                {"id": 2, "name": "another category"},
            ],
            "annotations": [
                {"id": 1, "image_id": image_id, "category_id": 1, "bbox": [0, 0, 1, 1], "extra": "raw payload"},
                {"id": 2, "image_id": 3, "category_id": 2, "bbox": [0, 0, 1, 1]},
            ],
        })
        .to_string(),
    )
    .unwrap();
}

fn graph_image(root: &Path, name: &str, rgb: [u8; 6]) {
    image::save_buffer(
        root.join("images").join(name),
        &rgb,
        2,
        1,
        image::ColorType::Rgb8,
    )
    .unwrap();
}

fn graph_item<'a>(result: &'a Value, page: &str, id: &str) -> &'a Value {
    result[page]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap_or_else(|| panic!("{id} not found in {result}"))
}

#[test]
fn coco_graph_comparison_survives_restart_and_rebuild() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","touch unexpected"]}"#,
    )
    .unwrap();
    fs::create_dir(root.join("images")).unwrap();
    graph_config(&root, serde_json::json!([]));
    graph_instances(&root, 1);
    graph_image(&root, "flip.png", [1, 2, 3, 4, 5, 6]);
    graph_image(&root, "color.png", [8, 9, 10, 11, 12, 13]);
    graph_image(&root, "control.png", [20, 21, 22, 23, 24, 25]);
    run(&root, &["snapshot"]);

    graph_config(
        &root,
        serde_json::json!([
            {"image_id": 1, "kind": "horizontal_flip"},
            {"image_id": 2, "kind": "color_update"},
        ]),
    );
    graph_instances(&root, 2);
    graph_image(&root, "flip.png", [4, 5, 6, 1, 2, 3]);
    graph_image(&root, "color.png", [8, 30, 10, 11, 31, 13]);
    run(&root, &["snapshot"]);

    // Index only after changing the working tree. Every CLI call opens fresh connections.
    fs::write(root.join("instances.json"), b"broken").unwrap();
    fs::remove_dir_all(root.join("images")).unwrap();
    fail(&root, &["graph", "context", "1"], "graph is missing");
    assert!(!root.join(".onedp/graph.sqlite3").exists());
    assert_eq!(graph(&root, &["index", "1"])["extracted"], 4);
    let incremental = graph(&root, &["index", "2"]);
    assert_eq!(incremental["extracted"], 3);
    assert_eq!(incremental["reused"], 5);

    let context = graph(
        &root,
        &["context", "2", "--dataset", "demo", "--limit", "1"],
    );
    assert_eq!(
        context["entities"]["items"],
        serde_json::json!(["demo:image:1"])
    );
    assert_eq!(context["entities"]["truncated"], true);
    let raw_context = run(&root, &["graph", "context", "2"]);
    for excluded in [
        "private category name",
        "raw payload",
        "bbox",
        "instances.json",
        "flip.png",
        "command",
    ] {
        assert!(!raw_context.contains(excluded));
    }

    let changes_args = ["changes", "1", "2", "--dataset", "demo"];
    let changes = graph(&root, &changes_args);
    assert_eq!(changes["changes"]["items"].as_array().unwrap().len(), 3);
    let flip = graph_item(&changes, "changes", "demo:image:1");
    assert_eq!(flip["pixel_change"], "changed");
    assert_eq!(flip["declaration_check"], "matches_horizontal_flip");
    assert_eq!(flip["cause"], "unknown");
    let color = graph_item(&changes, "changes", "demo:image:2");
    assert_eq!(color["declared_transformation"], "color_update");
    assert_eq!(color["pixel_change"], "changed");
    let annotation = graph_item(&changes, "changes", "demo:annotation:1");
    assert_eq!(annotation["row_changed"], true);
    assert_eq!(annotation["observed_edges_changed"], true);

    let original = graph(&root, &["neighbors", "1", "demo:annotation:1"]);
    assert_eq!(
        graph_item(&original, "neighbors", "demo:image:1")["relation"],
        "annotates"
    );
    let updated = graph(&root, &["neighbors", "2", "demo:annotation:1"]);
    assert_eq!(
        graph_item(&updated, "neighbors", "demo:image:2")["relation"],
        "annotates"
    );
    let scoped = graph(&root, &["neighbors", "2", "control:annotation:1"]);
    assert_eq!(
        graph_item(&scoped, "neighbors", "control:image:2")["relation"],
        "annotates"
    );

    let impact = graph(&root, &["impact", "1", "2", "demo:image:1"]);
    let affected = graph_item(&impact, "affected_neighbors", "demo:annotation:1");
    assert_eq!(affected["edge_observed_from"], true);
    assert_eq!(affected["edge_observed_to"], false);
    let explain = graph(&root, &["explain", "2", "demo:image:2"]);
    assert_eq!(
        explain["evidence"]["image_file"]["path"],
        "images/color.png"
    );
    assert_eq!(
        explain["evidence"]["pixel_dimensions"],
        serde_json::json!([2, 1])
    );
    let reverse = graph(&root, &["changes", "2", "1", "--dataset", "demo"]);
    assert!(graph_item(&reverse, "changes", "demo:image:1")["declared_transformation"].is_null());

    // Queries leave the immutable history and disposable graph untouched.
    let graph_path = root.join(".onedp/graph.sqlite3");
    let history_path = root.join(".onedp/history.sqlite3");
    let before = (
        fs::read(&graph_path).unwrap(),
        fs::read(&history_path).unwrap(),
    );
    assert_eq!(graph(&root, &changes_args), changes);
    assert_eq!(
        (
            fs::read(&graph_path).unwrap(),
            fs::read(&history_path).unwrap()
        ),
        before
    );

    // Build again from empty state in reverse index order.
    fs::remove_file(&graph_path).unwrap();
    assert_eq!(graph(&root, &["index", "2", "--rebuild"])["reused"], 0);
    graph(&root, &["index", "1", "--rebuild"]);
    assert_eq!(graph(&root, &changes_args), changes);
    assert_eq!(graph(&root, &["impact", "1", "2", "demo:image:1"]), impact);
    assert_eq!(
        graph(
            &root,
            &["context", "2", "--dataset", "demo", "--limit", "1"]
        ),
        context
    );
    assert!(!root.join("unexpected").exists());
}

#[test]
fn coco_graph_reports_gaps_and_isolates_pipelines() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    graph_config(&root, serde_json::json!([]));
    graph_instances(&root, 1);
    run(&root, &["snapshot"]);
    graph(&root, &["index", "1"]);
    let missing_file = graph(&root, &["explain", "1", "demo:image:1"]);
    assert_eq!(missing_file["presence"], "observed");
    assert_eq!(missing_file["evidence"]["image_file"]["status"], "missing");
    assert_eq!(
        missing_file["evidence"]["image_file"]["digest"],
        Value::Null
    );

    fs::write(
        root.join("instances.json"),
        r#"{"images":[{"id":1,"file_name":"../escape"},{"id":2,"file_name":"bad.png"},{"id":3,"file_name":"same.png"},{"id":3,"file_name":"duplicate.png"}],"categories":[],"annotations":[{"id":3,"image_id":2,"category_id":9}]}"#,
    )
    .unwrap();
    fs::create_dir(root.join("images")).unwrap();
    fs::write(root.join("images/bad.png"), b"not a PNG").unwrap();
    run(&root, &["snapshot"]);
    graph(&root, &["index", "2"]);

    let invalid = graph(&root, &["explain", "2", "demo:image:1"]);
    assert_eq!(invalid["presence"], "unknown");
    assert_eq!(invalid["coverage"]["images"]["coverage"], "partial");
    let invalid_image = graph(&root, &["explain", "2", "demo:image:2"]);
    assert_eq!(
        invalid_image["evidence"]["image_file"]["status"],
        "pixels_unavailable"
    );
    assert_eq!(invalid_image["coverage"]["unresolved_annotations"], 1);
    let duplicate = graph(&root, &["explain", "2", "demo:image:3"]);
    assert_eq!(duplicate["presence"], "unknown");
    let changes = graph(&root, &["changes", "1", "2", "--dataset", "demo"]);
    assert_eq!(
        graph_item(&changes, "changes", "demo:image:1")["status"],
        "unknown"
    );
    assert_eq!(
        graph_item(&changes, "changes", "demo:annotation:1")["status"],
        "removed"
    );
    fs::write(root.join("instances.json"), b"broken JSON").unwrap();
    run(&root, &["snapshot"]);
    graph(&root, &["index", "3"]);
    let malformed = graph(&root, &["explain", "3", "demo:annotation:1"]);
    assert_eq!(malformed["evidence"]["instances"]["status"], "invalid");
    assert_eq!(malformed["presence"], "unknown");

    let (_other_scratch, other) = fixture();
    run(&other, &["init"]);
    run(&other, &["snapshot"]);
    fs::copy(
        root.join(".onedp/graph.sqlite3"),
        other.join(".onedp/graph.sqlite3"),
    )
    .unwrap();
    fail(
        &other,
        &["graph", "context", "1"],
        "snapshot 1 is not indexed",
    );
    assert_eq!(graph(&other, &["index", "1"])["config_status"], "missing");
    assert_eq!(
        graph(&other, &["context", "1"])["entities"]["items"],
        serde_json::json!([])
    );
    fail(&other, &["graph", "context", "2"], "unknown snapshot 2");
    fail(
        &other,
        &["graph", "context", "1", "--limit", "101"],
        "not in",
    );
}

fn save_parquet_schema(root: &Path) {
    use parquet::{file::writer::SerializedFileWriter, schema::parser::parse_message_type};
    use std::sync::Arc;

    let schema = parse_message_type(
        "message items { REQUIRED INT64 id; OPTIONAL group meta { OPTIONAL BYTE_ARRAY name (UTF8); } }",
    )
    .unwrap();
    let file = File::create(root.join("items.parquet")).unwrap();
    SerializedFileWriter::new(file, Arc::new(schema), Default::default())
        .unwrap()
        .close()
        .unwrap();
}

#[test]
fn discovers_formats_and_maintains_graph_across_updates() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    fs::create_dir(root.join("images")).unwrap();
    fs::create_dir(root.join("labels")).unwrap();
    graph_instances(&root, 1);
    fs::rename(
        root.join("instances.json"),
        root.join("labels/instances.json"),
    )
    .unwrap();
    for name in ["flip.png", "color.png", "control.png"] {
        graph_image(&root, name, [1, 2, 3, 4, 5, 6]);
    }
    fs::write(
        root.join("items.csv"),
        "id,label,note\n01,\"a,b\",private row\n02,,\n",
    )
    .unwrap();
    fs::write(
        root.join("items.json"),
        r#"[{"id":1,"label":"private value"},{"id":"two","extra":true},{"id":null}]"#,
    )
    .unwrap();
    save_parquet_schema(&root);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","touch unexpected"]}"#,
    )
    .unwrap();

    assert_eq!(run(&root, &["snapshot"]), "1\n");
    let report = graph(&root, &["discover"]);
    assert_eq!(report["snapshot"], 1);
    assert_eq!(report["config_status"], "missing");
    assert_eq!(report["scan_truncated"], false);
    let sources = report["sources"]["items"].as_array().unwrap();
    let get = |path: &str| sources.iter().find(|item| item["path"] == path).unwrap();
    let coco = get("labels/instances.json");
    assert_eq!(coco["status"], "inferred");
    assert_eq!(coco["images"], "images");
    assert_eq!(coco["matched_images"], 3);
    let id = coco["dataset"].as_str().unwrap();
    let image = format!("{id}:image:1");
    assert_eq!(
        graph(&root, &["explain", "1", &image])["presence"],
        "observed"
    );
    let csv = &get("items.csv")["schema"];
    assert_eq!(csv["sampled_rows"], 2);
    assert_eq!(csv["fields"][0]["types"], serde_json::json!(["integer"]));
    assert_eq!(csv["fields"][1]["observed_nullable"], true);
    let json = &get("items.json")["schema"];
    assert_eq!(json["sampled_rows"], 3);
    assert_eq!(
        json["fields"][1]["types"],
        serde_json::json!(["integer", "string"])
    );
    let parquet = &get("items.parquet")["schema"];
    assert_eq!(parquet["status"], "declared");
    assert_eq!(parquet["sampled_rows"], 0);
    assert_eq!(
        parquet["fields"][1]["path"],
        serde_json::json!(["meta", "name"])
    );
    assert_eq!(parquet["fields"][1]["definition_level"], 2);
    assert!(!report.to_string().contains("private row"));
    assert!(!report.to_string().contains("private value"));
    assert!(!run(&root, &["graph", "context", "1"]).contains("items.csv"));

    graph_image(&root, "flip.png", [4, 5, 6, 1, 2, 3]);
    let second = invoke(&root, &["snapshot"]);
    assert_eq!(String::from_utf8_lossy(&second.stdout), "2\n");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("1 extracted, 7 reused"), "{stderr}");
    graph_instances(&root, 2);
    fs::rename(
        root.join("instances.json"),
        root.join("labels/instances.json"),
    )
    .unwrap();
    let third = invoke(&root, &["snapshot"]);
    assert_eq!(String::from_utf8_lossy(&third.stdout), "3\n");
    assert!(String::from_utf8_lossy(&third.stderr).contains("1 extracted, 7 reused"));

    let changes = graph(&root, &["changes", "1", "3", "--dataset", id]);
    assert_eq!(
        graph_item(&changes, "changes", &image)["pixel_change"],
        "changed"
    );
    let annotation = format!("{id}:annotation:1");
    assert_eq!(
        graph_item(&changes, "changes", &annotation)["observed_edges_changed"],
        true
    );
    let before_rebuild = graph(&root, &["discover", "3"]);
    fs::remove_file(root.join(".onedp/graph.sqlite3")).unwrap();
    let direct = graph(&root, &["discover", "3"]);
    assert_eq!(direct, before_rebuild);
    assert!(!root.join(".onedp/graph.sqlite3").exists());
    graph(&root, &["index", "3", "--rebuild"]);
    graph(&root, &["index", "1", "--rebuild"]);
    assert_eq!(
        graph(&root, &["changes", "1", "3", "--dataset", id]),
        changes
    );
    assert_eq!(graph(&root, &["discover", "3"]), before_rebuild);
    assert!(!root.join("onedp-graph.json").exists());
    assert!(!root.join("unexpected").exists());
}

#[test]
fn discovery_reports_limits_and_graph_failure_keeps_snapshot() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    let child = root.join("nested");
    fs::create_dir(&child).unwrap();
    run(&child, &["init"]);
    fs::write(child.join("private.csv"), "hidden\ntrue\n").unwrap();
    assert_eq!(run(&child, &["snapshot"]), "1\n");
    assert!(!child.join(".onedp/graph.sqlite3").exists());

    fs::create_dir(root.join("one")).unwrap();
    fs::create_dir(root.join("two")).unwrap();
    fs::write(root.join("one/photo.ppm"), b"P3\n1 1\n255\n1 2 3\n").unwrap();
    fs::write(root.join("two/photo.ppm"), b"P3\n1 1\n255\n4 5 6\n").unwrap();
    fs::write(
        root.join("instances.json"),
        r#"{"images":[{"id":1,"file_name":"photo.ppm"}],"categories":[],"annotations":[]}"#,
    )
    .unwrap();
    let mut oversized = b"PAR1".to_vec();
    oversized.resize((256 << 10) + 5, 0);
    oversized.extend_from_slice(&((256u32 << 10) + 1).to_le_bytes());
    oversized.extend_from_slice(b"PAR1");
    fs::write(root.join("huge.parquet"), oversized).unwrap();
    fs::write(
        root.join("large.csv"),
        format!("id,label\n{}", "1,hello\n".repeat(10000)),
    )
    .unwrap();
    fs::write(
        root.join("large.json"),
        format!("[{}{{\"id\":2}}]", "{\"id\":1},".repeat(10000)),
    )
    .unwrap();
    fs::write(root.join("broken.json"), "[{\"id\":1}, ...]").unwrap();
    for id in 0..128 {
        fs::write(root.join(format!("z-{id:03}.csv")), "a,b\n1,2\n").unwrap();
    }

    // The pipeline can commit while the separate derived graph destination is unusable.
    let graph_path = root.join(".onedp/graph.sqlite3");
    fs::create_dir(&graph_path).unwrap();
    let snapshot = invoke(&root, &["snapshot"]);
    assert!(snapshot.status.success());
    assert_eq!(String::from_utf8_lossy(&snapshot.stdout), "1\n");
    let stderr = String::from_utf8_lossy(&snapshot.stderr);
    assert!(
        stderr.contains("snapshot 1 saved, graph maintenance failed"),
        "{stderr}"
    );
    assert!(stderr.contains("onedp graph index 1"), "{stderr}");
    assert!(run(&root, &["log"]).starts_with("1  "));
    fs::remove_dir(&graph_path).unwrap();
    graph(&root, &["index", "1"]);
    let report = graph(&root, &["discover", "1", "--limit", "100"]);
    assert_eq!(report["scan_truncated"], true);
    assert_eq!(report["sources"]["truncated"], true);
    let sources = report["sources"]["items"].as_array().unwrap();
    assert_eq!(sources.len(), 100);
    let get = |path: &str| sources.iter().find(|item| item["path"] == path).unwrap();
    assert_eq!(get("instances.json")["status"], "ambiguous_image_root");
    assert!(get("instances.json")["images"].is_null());
    assert_eq!(get("huge.parquet")["schema"]["status"], "limit_exceeded");
    assert_eq!(get("broken.json")["schema"]["status"], "partial");
    for path in ["large.csv", "large.json"] {
        assert_eq!(get(path)["schema"]["status"], "sampled");
        assert_eq!(get(path)["schema"]["sampled_rows"], 32);
        assert_eq!(get(path)["schema"]["truncated"], true);
    }
    assert!(!report.to_string().contains("private.csv"));
    assert_eq!(
        graph(&root, &["context", "1"])["entities"]["items"],
        serde_json::json!([])
    );

    run(&root, &["init", "--no-graph"]);
    assert_eq!(run(&root, &["snapshot"]), "2\n");
    fail(
        &root,
        &["graph", "context", "2"],
        "snapshot 2 is not indexed",
    );
}

const DBT_MANIFEST: &str = include_str!("fixtures/interop/manifest.json");
const OPENLINEAGE_EVENTS: &str = include_str!("fixtures/interop/openlineage.jsonl");

fn interop_item<'a>(report: &'a Value, page: &str, key: &str, value: &str) -> &'a Value {
    report[page]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item[key] == value)
        .unwrap_or_else(|| panic!("{value:?} not in {page}: {report}"))
}

#[test]
fn interoperability_preserves_declared_and_reported_evidence_across_snapshots() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join("target/manifest.json"), DBT_MANIFEST).unwrap();
    fs::write(root.join("openlineage.jsonl"), OPENLINEAGE_EVENTS).unwrap();
    let first_event = OPENLINEAGE_EVENTS.lines().next().unwrap();
    fs::write(
        root.join("openlineage-replay.json"),
        format!("[{first_event}]"),
    )
    .unwrap();
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","touch unexpected"]}"#,
    )
    .unwrap();
    assert_eq!(run(&root, &["snapshot"]), "1\n");

    let context = graph(&root, &["context", "1"]);
    assert_eq!(context["interoperability"]["reported_events"], 3);
    for private in [
        "retail.daily_orders",
        "postgres://",
        "pos.orders",
        "fixture payload",
        "manifest.json",
    ] {
        assert!(!context.to_string().contains(private));
    }
    let report = graph(&root, &["interop", "1"]);
    let replay = interop_item(&report, "sources", "path", "openlineage.jsonl");
    assert_eq!(replay["evidence"]["duplicates"], 1);
    assert_eq!(replay["evidence"]["stripped"], 1);
    assert_eq!(report["summary"]["sources"], 3);
    let nodes = report["entities"]["items"].as_array().unwrap();
    let same_name = nodes
        .iter()
        .filter(|node| {
            node["record"]["kind"] == "dataset"
                && node["record"]["name"]["name"] == "retail.public.orders"
        })
        .collect::<Vec<_>>();
    assert_eq!(same_name.len(), 2);
    assert_ne!(same_name[0]["id"], same_name[1]["id"]);
    assert_ne!(
        same_name[0]["record"]["name"]["namespace"],
        same_name[1]["record"]["name"]["namespace"]
    );

    let run_node = nodes
        .iter()
        .find(|node| node["record"]["kind"] == "run")
        .unwrap();
    let run_id = run_node["id"].as_str().unwrap();
    let lifecycle = graph(&root, &["explain", "1", run_id]);
    assert_eq!(
        lifecycle["reported_lifecycle"],
        serde_json::json!({"start_events": 1, "terminal_events": 1})
    );
    assert_eq!(lifecycle["record"]["evidence"], "externally_reported");

    let find_resource = |unique_id: &str| {
        nodes
            .iter()
            .find(|node| node["record"]["unique_id"] == unique_id)
            .unwrap()["id"]
            .as_str()
            .unwrap()
    };
    let daily = find_resource("model.retail.daily_orders");
    let stage = find_resource("model.retail.stg_orders");
    let raw = find_resource("source.retail.pos.orders");
    let original_neighbors = graph(&root, &["neighbors", "1", daily]);
    assert_eq!(original_neighbors["neighbors"]["items"][0]["to"], stage);
    assert_eq!(original_neighbors["record"]["evidence"], "declared");

    let mut manifest: Value = serde_json::from_str(DBT_MANIFEST).unwrap();
    manifest["nodes"]["model.retail.daily_orders"]["depends_on"]["nodes"] =
        serde_json::json!(["source.retail.pos.orders", "model.retail.missing"]);
    fs::write(root.join("target/manifest.json"), manifest.to_string()).unwrap();
    let second = invoke(&root, &["snapshot"]);
    assert!(second.status.success());
    assert_eq!(String::from_utf8_lossy(&second.stdout), "2\n");
    assert!(String::from_utf8_lossy(&second.stderr).contains("1 extracted, 2 reused"));
    let second_report = graph(&root, &["interop", "2"]);
    let source = interop_item(&second_report, "sources", "path", "target/manifest.json");
    assert_eq!(source["status"], "partial");
    assert_eq!(source["evidence"]["unresolved"], 1);
    let impact = graph(&root, &["impact", "1", "2", daily]);
    let added = interop_item(&impact, "added_edges", "to", raw);
    assert_eq!(added["relation"], "declared_dependency");
    assert_eq!(impact["removed_observations"]["items"][0]["to"], stage);
    let changes = graph(&root, &["changes", "1", "2"]);
    assert_eq!(
        changes["interoperability"]["added_edges"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(graph(&root, &["neighbors", "1", daily]), original_neighbors);

    let export = run(&root, &["graph", "export-openlineage", "2"]);
    assert!(!export.contains("fixture payload"));
    let events: Vec<Value> = export
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["eventType"], "START");
    assert_eq!(events[2]["eventType"], "COMPLETE");
    assert!(events[0].get("outputs").is_none());
    let first_page = invoke(&root, &["graph", "export-openlineage", "2", "--limit", "1"]);
    assert!(String::from_utf8_lossy(&first_page.stderr).contains("use --offset 1"));
    assert_eq!(
        String::from_utf8_lossy(&first_page.stdout).to_string()
            + &run(
                &root,
                &["graph", "export-openlineage", "2", "--offset", "1"]
            ),
        export
    );

    let (_new_scratch, other) = fixture();
    run(&other, &["init", "--graph"]);
    fs::write(other.join("openlineage.jsonl"), &export).unwrap();
    run(&other, &["snapshot"]);
    assert_eq!(run(&other, &["graph", "export-openlineage", "1"]), export);
    assert!(graph(&other, &["explain", "1", daily])["record"].is_null());
    assert!(!root.join("unexpected").exists());

    let history = root.join(".onedp/history.sqlite3");
    let before = fs::read(&history).unwrap();
    fs::remove_file(root.join(".onedp/graph.sqlite3")).unwrap();
    graph(&root, &["index", "2", "--rebuild"]);
    graph(&root, &["index", "1", "--rebuild"]);
    assert_eq!(graph(&root, &["interop", "1"]), report);
    assert_eq!(graph(&root, &["changes", "1", "2"]), changes);
    assert_eq!(run(&root, &["graph", "export-openlineage", "2"]), export);
    assert_eq!(fs::read(&history).unwrap(), before);
}

#[test]
fn interoperability_reports_unsupported_malformed_and_limited_artifacts() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    fs::write(
        root.join("manifest.json"),
        r#"{"metadata":{"dbt_schema_version":"https://schemas.getdbt.com/dbt/manifest/v11.json"}}"#,
    )
    .unwrap();
    fs::create_dir(root.join("valid")).unwrap();
    fs::write(root.join("valid/manifest.json"), DBT_MANIFEST).unwrap();
    let mut event: Value =
        serde_json::from_str(OPENLINEAGE_EVENTS.lines().nth(2).unwrap()).unwrap();
    let terminal = event.to_string();
    event["eventTime"] = serde_json::json!("this timestamp is invalid");
    let invalid_time = event.to_string();
    event["schemaURL"] = serde_json::json!("https://example.net/unknown#/definitions/RunEvent");
    fs::write(
        root.join("openlineage-mixed.jsonl"),
        format!("bad bytes\n{invalid_time}\n{event}\n{terminal}\n"),
    )
    .unwrap();
    fs::write(root.join("openlineage-invalid.json"), "{").unwrap();
    let oversized = File::create(root.join("openlineage-large.jsonl")).unwrap();
    oversized.set_len((8 << 20) + 1).unwrap();
    let child = root.join("child");
    fs::create_dir(&child).unwrap();
    run(&child, &["init", "--graph"]);
    fs::write(child.join("openlineage.jsonl"), OPENLINEAGE_EVENTS).unwrap();
    run(&child, &["snapshot"]);
    run(&root, &["snapshot"]);
    let report = graph(&root, &["interop", "1", "--limit", "100"]);
    for (path, expected) in [
        ("manifest.json", "unsupported"),
        ("valid/manifest.json", "available"),
        ("openlineage-invalid.json", "invalid"),
        ("openlineage-large.jsonl", "limit_exceeded"),
        ("openlineage-mixed.jsonl", "partial"),
    ] {
        assert_eq!(
            interop_item(&report, "sources", "path", path)["status"],
            expected
        );
    }
    assert!(!report.to_string().contains("child/"));
    let mixed = interop_item(&report, "sources", "path", "openlineage-mixed.jsonl");
    assert_eq!(mixed["evidence"]["invalid"], 2);
    assert_eq!(mixed["evidence"]["unsupported"], 1);
    assert_eq!(mixed["evidence"]["accepted"], 1);
    let run_node = report["entities"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["record"]["kind"] == "run")
        .unwrap();
    let run_id = run_node["id"].as_str().unwrap();
    let explained = graph(&root, &["explain", "1", run_id]);
    assert_eq!(
        explained["reported_lifecycle"],
        serde_json::json!({"start_events":0,"terminal_events":1})
    );
    let output = invoke(&root, &["graph", "export-openlineage", "1"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("export has evidence gaps"));
    assert_eq!(String::from_utf8_lossy(&output.stdout).lines().count(), 1);

    let (_separate_scratch, static_only) = fixture();
    run(&static_only, &["init", "--graph"]);
    fs::write(static_only.join("manifest.json"), DBT_MANIFEST).unwrap();
    run(&static_only, &["snapshot"]);
    assert!(run(&static_only, &["graph", "export-openlineage", "1"]).is_empty());
}

#[test]
fn interop_routing_preserves_coco_datasets_named_dbt_and_ol() {
    let (_scratch, root) = fixture();
    init_v2(&root);
    run(&root, &["init", "--graph"]);
    fs::create_dir(root.join("images")).unwrap();
    graph_instances(&root, 1);
    graph_image(&root, "flip.png", [1, 2, 3, 4, 5, 6]);
    let datasets = ["dbt", "ol"].map(
        |id| serde_json::json!({"id": id, "annotations": "instances.json", "images": "images"}),
    );
    fs::write(
        root.join("onedp-graph.json"),
        serde_json::json!({"datasets": datasets}).to_string(),
    )
    .unwrap();
    fs::write(root.join("manifest.json"), DBT_MANIFEST).unwrap();
    fs::write(root.join("openlineage.jsonl"), OPENLINEAGE_EVENTS).unwrap();
    run(&root, &["snapshot"]);

    // Simulate the old projection shape that has COCO records only.
    let db = rusqlite::Connection::open(root.join(".onedp/graph.sqlite3")).unwrap();
    db.execute(
        "UPDATE graphs SET extractor = 'graph/3', payload = json_remove(payload, '$.interoperability')",
        [],
    ).unwrap();
    drop(db);
    fail(
        &root,
        &["graph", "interop", "1"],
        "no interoperability projection",
    );

    let compatible_queries = || {
        for dataset in ["dbt", "ol"] {
            let image = format!("{dataset}:image:1");
            let annotation = format!("{dataset}:annotation:1");
            let category = format!("{dataset}:category:1");
            let explained = graph(&root, &["explain", "1", &image]);
            assert_eq!(explained["presence"], "observed");
            assert_eq!(
                explained["evidence"]["image_file"]["path"],
                "images/flip.png"
            );
            let neighbors = graph(&root, &["neighbors", "1", &category]);
            assert_eq!(neighbors["neighbors"]["items"][0]["id"], annotation);
            let impact = graph(&root, &["impact", "1", "1", &annotation]);
            assert_eq!(impact["from_presence"], "observed");
            assert_eq!(impact["to_presence"], "observed");
        }
    };
    compatible_queries();
    graph(&root, &["index", "1"]);
    compatible_queries();

    let report = graph(&root, &["interop", "1"]);
    for prefix in ["dbt:resource:", "ol:event:"] {
        let id = report["entities"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["id"].as_str())
            .find(|id| id.starts_with(prefix))
            .unwrap();
        assert_eq!(graph(&root, &["explain", "1", id])["record"]["id"], id);
        assert!(graph(&root, &["neighbors", "1", id])["neighbors"]["items"].is_array());
        assert_eq!(
            graph(&root, &["impact", "1", "1", id])["to_record"]["id"],
            id
        );
    }
}

#[test]
fn interop_export_warns_when_only_extensions_are_stripped() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    let input = OPENLINEAGE_EVENTS.lines().next().unwrap();
    fs::write(root.join("openlineage.json"), input).unwrap();
    run(&root, &["snapshot"]);
    let report = graph(&root, &["interop", "1"]);
    let source = interop_item(&report, "sources", "path", "openlineage.json");
    assert_eq!(source["status"], "available");
    assert_eq!(source["evidence"]["stripped"], 1);

    let export = invoke(&root, &["graph", "export-openlineage", "1"]);
    assert!(export.status.success());
    let stdout = String::from_utf8_lossy(&export.stdout);
    assert_eq!(stdout.lines().count(), 1);
    let event: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(event["eventType"], "START");
    assert!(event["inputs"][0].get("facets").is_none());
    let stderr = String::from_utf8_lossy(&export.stderr);
    assert!(stderr.contains("export has evidence gaps"), "{stderr:?}");
    assert!(!stderr.contains("fixture payload"));
}

#[test]
fn interop_provenance_only_changes_distinguish_equal_source_counts() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    let event = OPENLINEAGE_EVENTS.lines().next().unwrap();
    let steady = "openlineage.jsonl";
    let former = "openlineage-sensitive-former.json";
    let replacement = "openlineage-sensitive-replacement.json";
    fs::write(root.join(steady), format!("{event}\n")).unwrap();
    fs::write(root.join(former), event).unwrap();
    run(&root, &["snapshot"]);
    fs::rename(root.join(former), root.join(replacement)).unwrap();
    run(&root, &["snapshot"]);

    let report = graph(&root, &["interop", "1"]);
    let event_id = interop_item(&report, "entities", "kind", "event")["id"]
        .as_str()
        .unwrap();
    let changes = graph(&root, &["changes", "1", "2", "--limit", "1"]);
    let changed = interop_item(
        &changes["interoperability"],
        "changed_entities",
        "id",
        event_id,
    );
    let before = &changed["from"]["provenance"];
    let after = &changed["to"]["provenance"];
    assert_ne!(before, after);
    assert_eq!(before["source_count"], 2);
    assert_eq!(after["source_count"], 2);
    for evidence in [before, after] {
        assert_eq!(evidence["source_set_digest"].as_str().unwrap().len(), 64);
    }
    let impact = graph(&root, &["impact", "1", "2", event_id, "--limit", "1"]);
    assert_eq!(&impact["from_record"]["provenance"], before);
    assert_eq!(&impact["to_record"]["provenance"], after);
    for response in [changes.to_string(), impact.to_string()] {
        for private in [former, replacement, steady, "fixture payload"] {
            assert!(!response.contains(private));
        }
    }
}

#[test]
fn manifest_page_does_not_decode_rows_outside_its_bounds() {
    let (_scratch, root) = fixture();
    init_v2(&root);
    run(&root, &["snapshot"]);
    for path in ["x", "y", "z"] {
        fs::write(root.join(path), path).unwrap();
    }
    run(&root, &["snapshot"]);
    let db = rusqlite::Connection::open(root.join(".onedp/history.sqlite3")).unwrap();
    db.execute(
        "UPDATE files SET size=-1 WHERE snapshot=2 AND path IN ('x','z')",
        [],
    )
    .unwrap();
    let diff = run(&root, &["diff", "1", "2", "--after", "x", "--limit", "1"]);
    assert!(diff.starts_with("A\t\"y\""));
    assert_eq!(diff.lines().count(), 1);
    let page = lineage(&root, &["lineage", "2", "--after", "x", "--limit", "1"]);
    let files = page["files"].as_object().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files["y"]["size"], 1);
    assert!(!invoke(&root, &["lineage", "2"]).status.success());
}

#[test]
fn blocked_output_allows_snapshot_and_resumes_the_original_result() {
    use std::io::Read;
    use std::process::Stdio;

    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    run(&root, &["snapshot"]);
    for i in 0..4000 {
        fs::write(root.join(format!("file-{i:04}")), []).unwrap();
    }
    run(&root, &["snapshot"]);
    // Leave enough pending output to fill a pipe on both supported platforms.
    for (i, args) in [vec!["lineage"], vec!["diff", "1", "2"], vec!["diff", "1"]]
        .into_iter()
        .enumerate()
    {
        let expected = run(&root, &args);
        assert!(expected.len() > 256 * 1024);
        let mut reader = Command::new(env!("CARGO_BIN_EXE_onedp"))
            .args(args)
            .current_dir(&root)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = reader.stdout.take().unwrap();
        let mut actual = vec![0; 32 * 1024];
        pipe.read_exact(&mut actual).unwrap();
        assert_eq!(actual, expected.as_bytes()[..actual.len()]);
        fs::write(root.join(format!("concurrent-{i}")), b"new version").unwrap();
        assert_eq!(run(&root, &["snapshot"]).trim(), (i + 3).to_string());
        assert!(reader.try_wait().unwrap().is_none());
        pipe.read_to_end(&mut actual).unwrap();
        assert!(reader.wait().unwrap().success());
        assert_eq!(actual, expected.as_bytes());
    }
}

#[test]
fn restore_path_recovers_only_the_pinned_object() {
    let (scratch, root) = fixture();
    init_v2(&root);
    fs::create_dir(root.join("ledger")).unwrap();
    let path = "ledger/transactions.bin";
    let input = root.join(path);
    let content: Vec<u8> = (0..140_000).map(|n| (n % 251) as u8).collect();
    fs::write(&input, &content).unwrap();
    fs::set_permissions(&input, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.join("broken"), b"wrong").unwrap();
    run(&root, &["snapshot"]);
    fs::write(&input, []).unwrap();
    fs::set_permissions(&input, fs::Permissions::from_mode(0o644)).unwrap();
    run(&root, &["snapshot"]);

    let db = rusqlite::Connection::open(root.join(".onedp/history.sqlite3")).unwrap();
    corrupt_object(&root, "broken");
    db.execute("UPDATE files SET size=-1 WHERE path='onedp.json'", [])
        .unwrap();

    let target = scratch.path().join("november");
    let to = target.to_str().unwrap();
    run(&root, &["restore", "1", "--path", path, "--to", to]);
    assert_eq!(fs::read(&target).unwrap(), content);
    assert_eq!(
        target.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    fail(
        &root,
        &["restore", "2", "--path", path, "--to", to],
        "already exists",
    );
    assert_eq!(fs::read(&target).unwrap(), content);
    fs::remove_file(&target).unwrap();
    run(&root, &["restore", "--path", path, "--to", to]);
    assert!(fs::read(&target).unwrap().is_empty());
    assert_eq!(
        target.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::remove_file(&target).unwrap();

    fail(
        &root,
        &["restore", "1", "--path", "broken", "--to", to],
        "failed verification",
    );
    db.execute(
        "UPDATE files SET size=size+1 WHERE snapshot=1 AND path=?1",
        [path],
    )
    .unwrap();
    fail(
        &root,
        &["restore", "1", "--path", path, "--to", to],
        "failed verification",
    );
    fail(
        &root,
        &["restore", "1", "--path", "missing", "--to", to],
        "not found",
    );
    fail(
        &root,
        &["restore", "99", "--path", path, "--to", to],
        "unknown snapshot",
    );
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 1);
}

#[test]
fn restore_path_requires_safe_source_and_new_external_file() {
    let (scratch, root) = fixture();
    run(&root, &["init"]);
    run(&root, &["snapshot"]);
    let target = scratch.path().join("out");
    let to = target.to_str().unwrap();
    for path in [
        "../onedp.json",
        "/onedp.json",
        ".git/config",
        ".onedp/x",
        "a//b",
        "./onedp.json",
    ] {
        fail(
            &root,
            &["restore", "--path", path, "--to", to],
            "invalid snapshot path",
        );
    }
    fail(&root, &["restore", "--path", "onedp.json"], "--to");
    fail(
        &root,
        &["restore", "--path", "onedp.json", "--to", "inside"],
        "outside initialized",
    );
    assert!(!target.exists());
    symlink(root.join("untouched"), &target).unwrap();
    fail(
        &root,
        &["restore", "--path", "onedp.json", "--to", to],
        "already exists",
    );
    assert!(target.is_symlink());
    assert!(!root.join("untouched").exists());
}

#[test]
fn concurrent_single_file_restores_publish_one_winner() {
    let (scratch, root) = fixture();
    run(&root, &["init"]);
    for value in ["first", "second"] {
        fs::write(root.join("ledger"), value).unwrap();
        run(&root, &["snapshot"]);
    }
    let target = scratch.path().join("winner");
    let children: Vec<_> = ["1", "2"]
        .iter()
        .map(|id| {
            Command::new(env!("CARGO_BIN_EXE_onedp"))
                .current_dir(&root)
                .args(["restore", id, "--path", "ledger", "--to"])
                .arg(&target)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let results: Vec<_> = children
        .into_iter()
        .map(|mut child| child.wait().unwrap().success())
        .collect();
    assert!(results[0] ^ results[1]);
    assert_eq!(
        fs::read_to_string(target).unwrap(),
        if results[0] { "first" } else { "second" }
    );
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 2);
}

#[test]
fn interrupted_pack_publication_rolls_back_and_retries() {
    use std::time::{Duration, Instant};
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    run(&root, &["snapshot"]);
    let state = root.join(".onedp");
    let packs = state.join("packs");
    let db = rusqlite::Connection::open(state.join("history.sqlite3")).unwrap();
    let committed: String = db
        .query_row("SELECT pack FROM objects LIMIT 1", [], |r| r.get(0))
        .unwrap();
    db.execute_batch("BEGIN; SELECT id FROM snapshots").unwrap();
    fs::write(root.join("a"), b"unpublished").unwrap();
    let mut writer = Command::new(env!("CARGO_BIN_EXE_onedp"))
        .current_dir(&root)
        .arg("snapshot")
        .spawn()
        .unwrap();
    let start = Instant::now();
    let orphan = loop {
        if let Ok(name) = fs::read_to_string(packs.join("publishing")) {
            if name.len() == 64 && name != committed && packs.join(&name).is_file() {
                break packs.join(name);
            }
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    };
    writer.kill().unwrap();
    writer.wait().unwrap();
    db.execute_batch("ROLLBACK").unwrap();
    fs::write(root.join("a"), b"retry").unwrap();
    assert_eq!(run(&root, &["snapshot"]).trim(), "2");
    assert!(!orphan.exists());
    assert!(packs.join(committed).is_file());
    let prior = root.parent().unwrap().join("prior");
    run(&root, &["restore", "1", "--to", prior.to_str().unwrap()]);
    assert!(!prior.join("a").exists());
}

#[test]
fn packs_share_duplicate_bytes_and_only_append_changed_objects() {
    use sha2::{Digest, Sha256};
    let (scratch, root) = fixture();
    run(&root, &["init"]);
    for i in 0..64 {
        fs::write(root.join(i.to_string()), b"shared").unwrap();
    }
    run(&root, &["snapshot"]);
    fs::write(root.join("0"), b"changed").unwrap();
    run(&root, &["snapshot"]);
    run(&root, &["snapshot"]);
    let db = rusqlite::Connection::open(root.join(".onedp/history.sqlite3")).unwrap();
    let count: i64 = db
        .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 4); // two file payloads, config, ignore rule
    let mut stmt = db
        .prepare("SELECT DISTINCT pack FROM objects ORDER BY pack")
        .unwrap();
    let packs: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(packs.len(), 2);
    for name in packs {
        let bytes = fs::read(root.join(".onedp/packs").join(&name)).unwrap();
        assert_eq!(hex::encode(Sha256::digest(bytes)), name);
    }
    let second = hex::encode(Sha256::digest(b"changed"));
    assert_eq!(
        fs::read(root.join(".onedp/packs").join(second)).unwrap(),
        b"changed"
    );
    let moved = scratch.path().join("moved");
    fs::rename(&root, &moved).unwrap();
    let out = scratch.path().join("out");
    run(&moved, &["restore", "2", "--to", out.to_str().unwrap()]);
    assert_eq!(fs::read(out.join("0")).unwrap(), b"changed");
    assert_eq!(fs::read(out.join("1")).unwrap(), b"shared");
}

#[test]
fn legacy_blob_history_remains_writable_without_migration() {
    use sha2::{Digest, Sha256};
    let (scratch, root) = fixture();
    let state = root.join(".onedp");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let db = rusqlite::Connection::open(state.join("history.sqlite3")).unwrap();
    db.execute_batch("PRAGMA user_version=1;
        CREATE TABLE snapshots(id INTEGER PRIMARY KEY,parent INTEGER REFERENCES snapshots(id),created_at INTEGER NOT NULL,message TEXT NOT NULL,run TEXT);
        CREATE TABLE objects(id INTEGER PRIMARY KEY,digest TEXT UNIQUE NOT NULL,content BLOB NOT NULL);
        CREATE TABLE files(snapshot INTEGER NOT NULL REFERENCES snapshots(id),path TEXT NOT NULL,object INTEGER NOT NULL REFERENCES objects(id),size INTEGER NOT NULL,executable INTEGER NOT NULL,PRIMARY KEY(snapshot,path));
        INSERT INTO snapshots VALUES(1,NULL,1,'legacy',NULL);").unwrap();
    let original = b"name\nlegacy\n";
    db.execute(
        "INSERT INTO objects VALUES(1,?1,?2)",
        rusqlite::params![hex::encode(Sha256::digest(original)), original],
    )
    .unwrap();
    db.execute(
        "INSERT INTO files VALUES(1,'data.csv',1,?1,0)",
        [i64::try_from(original.len()).unwrap()],
    )
    .unwrap();
    run(&root, &["init"]);
    fs::write(root.join("data.csv"), b"name\nnew\n").unwrap();
    assert_eq!(run(&root, &["snapshot"]).trim(), "2");
    run(&root, &["graph", "index", "1"]);
    let out = scratch.path().join("legacy");
    run(
        &root,
        &[
            "restore",
            "1",
            "--path",
            "data.csv",
            "--to",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(fs::read(out).unwrap(), original);
    assert!(!state.join("packs").exists());
    let saved: Vec<u8> = db.query_row("SELECT content FROM objects JOIN files ON files.object=objects.id WHERE snapshot=2 AND path='data.csv'",[],|r|r.get(0)).unwrap();
    assert_eq!(saved, b"name\nnew\n");
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn merkle_roots_share_pages_and_skip_unchanged_corrupt_subtrees() {
    use sha2::{Digest, Sha256};
    let (scratch, root) = fixture();
    run(&root, &["init"]);
    for i in 0..384 {
        fs::write(root.join(format!("p{i:04}")), b"same").unwrap();
    }
    run(&root, &["snapshot"]);
    let db = rusqlite::Connection::open(root.join(".onedp/history.sqlite3")).unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM manifest_pages", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    let initial = count();
    run(&root, &["snapshot"]);
    assert_eq!(initial, count());
    let distinct: i64 = db
        .query_row("SELECT count(DISTINCT hash) FROM manifest_roots", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(distinct, 1);
    fs::write(root.join("p0000"), b"edit").unwrap();
    run(&root, &["snapshot"]);
    assert!((1..initial).contains(&(count() - initial)));
    let before = lineage(&root, &["lineage", "1"]);
    let after = lineage(&root, &["lineage", "3"]);
    assert_ne!(before["files"]["p0000"], after["files"]["p0000"]);
    assert_eq!(before["files"]["p0300"], after["files"]["p0300"]);
    let expected = run(&root, &["diff", "1", "3"]);
    assert_eq!(expected.lines().count(), 1);
    assert!(expected.starts_with("M\t\"p0000\""));

    let mut stmt = db.prepare("SELECT hash,body FROM manifest_pages").unwrap();
    let mut corrupt = None;
    for row in stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })
        .unwrap()
    {
        let (hash, body) = row.unwrap();
        assert_eq!(
            hash,
            hex::encode(
                Sha256::new()
                    .chain_update(b"onedp-manifest-v1\0")
                    .chain_update(&body)
                    .finalize()
            )
        );
        let page: Value = serde_json::from_slice(&body).unwrap();
        if page["Files"]
            .as_array()
            .is_some_and(|entries| entries.iter().any(|v| v[0] == "p0300"))
        {
            corrupt = Some(hash);
        }
    }
    db.execute(
        "UPDATE manifest_pages SET body=x'00' WHERE hash=?1",
        [corrupt.unwrap()],
    )
    .unwrap();
    assert_eq!(run(&root, &["diff", "1", "3"]), expected);
    let out = scratch.path().join("old");
    run(
        &root,
        &[
            "restore",
            "1",
            "--path",
            "p0000",
            "--to",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(fs::read(out).unwrap(), b"same");
    fail(
        &root,
        &["restore", "3"],
        "manifest page failed verification",
    );
    assert!(!scratch.path().join("pipeline-restore-3").exists());
    // Force new pages and payloads to be prepared before encountering the bad page.
    fs::write(root.join("p0000"), b"another edit").unwrap();
    let prior_count = count();
    fail(&root, &["snapshot"], "manifest page failed verification");
    assert_eq!(count(), prior_count);
    assert_eq!(
        db.query_row("SELECT max(snapshot) FROM manifest_roots", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn sparse_graph_updates_publish_atomically_and_keep_old_evidence() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::create_dir(root.join("images")).unwrap();
    graph_config(&root, serde_json::json!([]));
    graph_instances(&root, 1);
    graph_image(&root, "flip.png", [10; 6]);
    run(&root, &["snapshot"]);
    let first = graph(&root, &["index", "1"]);
    assert_eq!(first["image_paths_checked"], 6);
    let explain = |id| graph(&root, &["explain", id, "demo:image:1"]);
    let initial = explain("1");

    run(&root, &["snapshot"]);
    let noop = graph(&root, &["index", "2"]);
    assert_eq!(noop["manifest_changes"], 0);
    assert_eq!(noop["image_paths_checked"], 0);
    assert_eq!(noop["extracted"], 0);

    fs::write(root.join("notes.txt"), "first").unwrap();
    run(&root, &["snapshot"]);
    let unrelated = graph(&root, &["index", "3"]);
    assert_eq!(unrelated["manifest_changes"], 1);
    assert_eq!(unrelated["image_paths_checked"], 0);

    let db = rusqlite::Connection::open(root.join(".onedp/graph.sqlite3")).unwrap();
    let parts = || {
        db.query_row("SELECT count(*) FROM graph_parts", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    let before = parts();
    graph_image(&root, "flip.png", [20; 6]);
    run(&root, &["snapshot"]);
    db.execute_batch(
        "CREATE TRIGGER reject_pin BEFORE INSERT ON graph_pins
        WHEN NEW.snapshot=4 BEGIN SELECT RAISE(ABORT,'pin rejected'); END",
    )
    .unwrap();
    fail(&root, &["graph", "index", "4"], "pin rejected");
    fail(&root, &["graph", "context", "4"], "not indexed");
    assert_eq!(
        db.query_row("SELECT snapshot FROM graph_cursor", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        3
    );
    assert_eq!(parts(), before);
    assert_eq!(initial, explain("1"));
    db.execute_batch("DROP TRIGGER reject_pin").unwrap();
    let edit = graph(&root, &["index", "4"]);
    assert_eq!(edit["manifest_changes"], 1);
    assert_eq!(edit["image_paths_checked"], 2);
    assert_eq!(edit["extracted"], 1);
    let edited = explain("4");
    assert_ne!(initial["evidence"], edited["evidence"]);

    fs::remove_file(root.join("images/flip.png")).unwrap();
    run(&root, &["snapshot"]);
    let deletion = graph(&root, &["index", "5"]);
    assert_eq!(deletion["manifest_changes"], 1);
    assert_eq!(deletion["image_paths_checked"], 2);
    assert_eq!(deletion["extracted"], 0);
    let missing = explain("5");
    assert_eq!(missing["evidence"]["image_file"]["status"], "missing");
    assert_eq!(initial, explain("1"));
    assert_eq!(edited, explain("4"));
    graph(&root, &["index", "5", "--rebuild"]);
    assert_eq!(missing, explain("5"));
}

#[test]
fn inferred_graph_rechecks_image_root_membership_and_repairs_damaged_parts() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    for dir in ["a", "b"] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("photo.ppm"), b"P3\n1 1\n255\n1 2 3\n").unwrap();
    }
    fs::write(
        root.join("instances.json"),
        r#"{"images":[{"id":1,"file_name":"photo.ppm"}],"categories":[],"annotations":[]}"#,
    )
    .unwrap();
    let mapping = |id| graph(&root, &["discover", id])["sources"]["items"][0].clone();
    run(&root, &["snapshot"]);
    assert_eq!(mapping("1")["status"], "ambiguous_image_root");
    fs::remove_file(root.join("a/photo.ppm")).unwrap();
    run(&root, &["snapshot"]);
    assert_eq!(mapping("2")["images"], "b");
    let context = graph(&root, &["context", "2"]);
    assert_eq!(context["datasets"]["items"].as_array().unwrap().len(), 1);
    fs::rename(root.join("b/photo.ppm"), root.join("b/other.ppm")).unwrap();
    run(&root, &["snapshot"]);
    assert_eq!(mapping("3")["status"], "unresolved_image_root");
    assert_eq!(mapping("1")["status"], "ambiguous_image_root");
    assert_eq!(context, graph(&root, &["context", "2"]));

    let side = rusqlite::Connection::open(root.join(".onedp/graph.sqlite3")).unwrap();
    side.execute(
        "UPDATE graph_parts SET payload=x'00' WHERE hash=(
            SELECT descriptor FROM graph_versions JOIN graph_pins USING(root) WHERE snapshot=2)",
        [],
    )
    .unwrap();
    fail(&root, &["graph", "context", "2"], "failed verification");
    graph(&root, &["index", "2", "--rebuild"]);
    assert_eq!(context, graph(&root, &["context", "2"]));
}

#[test]
fn json_flag_emits_versioned_envelopes_and_keeps_run_stdout_clean() {
    let (_scratch, root) = fixture();
    let init: Value = serde_json::from_str(&run(&root, &["--json", "init"])).unwrap();
    assert_eq!(init["schema_version"], 1);
    assert!(init["root"]
        .as_str()
        .unwrap()
        .ends_with(root.file_name().unwrap().to_str().unwrap()));

    fs::write(root.join("data.csv"), "id,val\n1,a\n2,b\n").unwrap();
    let snap: Value =
        serde_json::from_str(&run(&root, &["snapshot", "--json", "-m", "v1"])).unwrap();
    assert_eq!(snap["schema_version"], 1);
    assert_eq!(snap["snapshot"], 1);

    let status: Value = serde_json::from_str(&run(&root, &["status", "--json"])).unwrap();
    assert_eq!(status["schema_version"], 1);
    assert_eq!(status["head"], 1);
    assert_eq!(status["clean"], true);
    assert_eq!(status["changes"].as_array().unwrap().len(), 0);

    let log: Value = serde_json::from_str(&run(&root, &["log", "--json"])).unwrap();
    assert_eq!(log["schema_version"], 1);
    assert_eq!(log["snapshots"][0]["id"], 1);
    assert_eq!(log["snapshots"][0]["message"], "v1");

    // Noisy failing ETL command: stdout must stay pure JSON and exit code 42 is preserved.
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","echo noisy-child-stdout && printf 'id,val\n1,a\n' > data.csv && exit 42"]}"#,
    )
    .unwrap();
    let out = invoke(&root, &["run", "--json"]);
    assert_eq!(out.status.code(), Some(42));
    let run_json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(run_json["schema_version"], 1);
    assert_eq!(run_json["before"], 2);
    assert_eq!(run_json["after"], 3);
    assert_eq!(run_json["exit_code"], 42);
    assert_eq!(run_json["ok"], false);
    assert!(String::from_utf8_lossy(&out.stderr).contains("noisy-child-stdout"));

    let diff: Value = serde_json::from_str(&run(&root, &["diff", "2", "3", "--json"])).unwrap();
    assert_eq!(diff["schema_version"], 1);
    assert_eq!(diff["from"], 2);
    assert_eq!(diff["to"], 3);
    assert_eq!(diff["changes"][0]["kind"], "modified");
    assert_eq!(diff["changes"][0]["path"], "data.csv");

    let export = root.parent().unwrap().join("json-restore");
    let restored: Value = serde_json::from_str(&run(
        &root,
        &["restore", "2", "--to", export.to_str().unwrap(), "--json"],
    ))
    .unwrap();
    assert_eq!(restored["schema_version"], 1);
    assert_eq!(restored["snapshot"], 2);
    assert!(restored["destination"]
        .as_str()
        .unwrap()
        .contains("json-restore"));
}

#[test]
fn broken_pipe_exits_quietly_without_panicking() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join("data.csv"), "id\n1\n").unwrap();
    run(&root, &["snapshot", "-m", "v1"]);

    assert_closed_pipe(&root, &["status"]);
}

fn assert_closed_pipe(root: &Path, args: &[&str]) {
    let (read_end, write_end) = std::io::pipe().unwrap();
    drop(read_end);
    let output = Command::new(env!("CARGO_BIN_EXE_onedp"))
        .current_dir(root)
        .args(args)
        .stdout(std::process::Stdio::from(write_end))
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert!(output.status.success(), "status: {:?}", output.status);
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn json_parse_errors_use_json_envelope_and_preserve_help_and_version() {
    let (_scratch, root) = fixture();
    for args in [
        &["--json", "snapshot", "--not-a-flag"][..],
        &["preview", "--not-a-flag", "--json"][..],
        &["snapshot", "--not-a-flag", "--json"][..],
        &["--json"][..],
    ] {
        let output = invoke(&root, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["schema_version"], 1);
        assert_eq!(error["error"]["code"], 2);
        assert_eq!(error["error"]["kind"], "usage");
        assert!(error["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("error:"));
    }

    for flag in ["--help", "--version"] {
        let normal = invoke(&root, &[flag]);
        let output = invoke(&root, &["--json", flag]);
        assert_eq!(output.status.code(), Some(0));
        assert!(!output.stdout.is_empty());
        assert_eq!(output.stdout, normal.stdout);
        assert!(output.stderr.is_empty());
    }

    let plain = invoke(&root, &["snapshot", "--not-a-flag"]);
    assert_eq!(plain.status.code(), Some(2));
    assert!(plain.stderr.starts_with(b"error: unexpected argument"));
}

#[cfg(unix)]
#[test]
fn run_terminated_by_signal_records_and_returns_signal_exit_code() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","kill -TERM $$"]}"#,
    )
    .unwrap();

    let output = invoke(&root, &["run"]);
    assert_eq!(output.status.code(), Some(128 + 15));
    let failed = lineage(&root, &["lineage", "2"]);
    assert_eq!(
        failed["snapshot"]["message"],
        "After ETL (failed, exit 143)"
    );
    assert_eq!(failed["snapshot"]["run"]["before"], 1);
    assert_eq!(failed["snapshot"]["run"]["exit_code"], 143);
}

#[test]
fn ignore_rules_skip_gitignored_and_onedpignored_files() {
    let (_temp, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join(".gitignore"), "/.onedp/\n.env\n.venv/\n*.tmp\n").unwrap();
    fs::write(root.join(".onedpignore"), "scratch/\n!keep.tmp\n").unwrap();
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(root.join(".git/info/exclude"), "local.bak\n").unwrap();
    fs::write(
        root.join("onedp.json"),
        r#"{"command":[],"exclude":["ignored_by_config.csv"]}"#,
    )
    .unwrap();

    fs::write(root.join(".env"), "TOKEN=secret\n").unwrap();
    fs::create_dir_all(root.join(".venv")).unwrap();
    fs::write(root.join(".venv/lib.py"), "x = 1\n").unwrap();
    fs::create_dir_all(root.join("scratch")).unwrap();
    fs::write(root.join("scratch/notes.txt"), "tmp\n").unwrap();
    fs::write(root.join("drop.tmp"), "drop\n").unwrap();
    fs::write(root.join("keep.tmp"), "keep\n").unwrap();
    fs::write(root.join("local.bak"), "bak\n").unwrap();
    fs::write(root.join("ignored_by_config.csv"), "a\n1\n").unwrap();
    fs::write(root.join("data.csv"), "id,v\n1,2\n").unwrap();

    assert_eq!(run(&root, &["snapshot", "-m", "clean"]).trim(), "1");
    let files = lineage(&root, &["lineage", "1"])["files"]
        .as_object()
        .unwrap()
        .clone();
    assert!(files.contains_key("data.csv"));
    assert!(files.contains_key("keep.tmp"));
    assert!(!files.contains_key(".env"));
    assert!(!files.contains_key(".venv/lib.py"));
    assert!(!files.contains_key("scratch/notes.txt"));
    assert!(!files.contains_key("drop.tmp"));
    assert!(!files.contains_key("local.bak"));
    assert!(!files.contains_key("ignored_by_config.csv"));

    // Status also respects ignore rules.
    assert!(run(&root, &["status"]).contains("Working tree clean"));
}

#[test]
fn secret_gate_blocks_non_ignored_secrets_unless_explicitly_allowed() {
    let (_temp, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join("data.csv"), "id\n1\n").unwrap();
    assert_eq!(run(&root, &["snapshot", "-m", "base"]).trim(), "1");

    // Non-ignored .env is refused, leaving catalog at snapshot 1.
    fs::write(root.join(".env"), "API_KEY=secret\n").unwrap();
    fail(&root, &["snapshot", "-m", "blocked"], "likely secret");
    assert!(run(&root, &["log"]).lines().count() == 1);

    // .env.example and id_rsa.pub are allowed; server.key is blocked.
    fs::remove_file(root.join(".env")).unwrap();
    fs::write(root.join(".env.example"), "API_KEY=\n").unwrap();
    fs::write(root.join("id_rsa.pub"), "ssh-rsa AAAA\n").unwrap();
    assert_eq!(run(&root, &["snapshot", "-m", "examples"]).trim(), "2");

    fs::write(root.join("server.key"), "PRIVATE KEY\n").unwrap();
    fail(&root, &["snapshot", "-m", "key"], "server.key");

    // Explicit --allow-secret overrides the gate.
    assert_eq!(
        run(&root, &["snapshot", "-m", "forced", "--allow-secret"]).trim(),
        "3"
    );
    assert!(lineage(&root, &["lineage", "3"])["files"]
        .as_object()
        .unwrap()
        .contains_key("server.key"));

    // Inclusion selects a path, but cannot authorize a secret.
    fs::write(
        root.join("onedp.json"),
        r#"{"command":[],"include":["server.key"]}"#,
    )
    .unwrap();
    fail(&root, &["snapshot", "-m", "included"], "likely secret");
}

#[test]
fn git_exclude_is_read_from_linked_worktree_common_directory() {
    let (scratch, root) = fixture();
    let common = scratch.path().join("main.git");
    let linked = common.join("worktrees/pipeline");
    fs::create_dir_all(&linked).unwrap();
    fs::create_dir_all(common.join("info")).unwrap();
    fs::create_dir_all(linked.join("info")).unwrap();
    fs::write(common.join("info/exclude"), "local-secret.csv\n").unwrap();
    fs::write(linked.join("info/exclude"), "data.csv\n").unwrap();
    fs::write(linked.join("commondir"), "../..\n").unwrap();
    fs::write(root.join("local-secret.csv"), "private\n").unwrap();
    fs::write(root.join("data.csv"), "id\n1\n").unwrap();

    for (i, gitdir) in [linked.to_str().unwrap(), "../main.git/worktrees/pipeline"]
        .iter()
        .enumerate()
    {
        fs::write(root.join(".git"), format!("gitdir: {gitdir}\n")).unwrap();
        if i == 0 {
            run(&root, &["init"]);
        }
        let id = run(&root, &["snapshot"]);
        let files = lineage(&root, &["lineage", id.trim()]);
        let files = files["files"].as_object().unwrap();
        assert!(!files.contains_key("local-secret.csv"));
        assert!(files.contains_key("data.csv"));
        assert!(run(&root, &["status"]).contains("Working tree clean"));
    }

    fs::remove_file(linked.join("commondir")).unwrap();
    let id = run(&root, &["snapshot"]);
    let separate = lineage(&root, &["lineage", id.trim()]);
    assert!(separate["files"]["data.csv"].is_null());
    assert!(separate["files"]["local-secret.csv"].is_object());

    fs::write(root.join(".git"), "invalid\n").unwrap();
    fail(&root, &["snapshot"], "invalid .git file");
}

#[test]
fn secret_refusal_returns_policy_exit_code() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join(".env"), "TOKEN=synthetic\n").unwrap();
    let output = invoke(&root, &["snapshot", "--json"]);
    assert_eq!(output.status.code(), Some(3));
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], 3);
    assert_eq!(error["error"]["kind"], "refused");
    assert_eq!(invoke(&root, &["snapshot"]).status.code(), Some(3));
}

#[test]
fn profile_saved_versions_only() {
    for legacy in [false, true] {
        let (_scratch, root) = fixture();
        if legacy {
            init_v2(&root)
        } else {
            run(&root, &["init"]);
        }
        let file = root.join("data.csv");
        for data in ["x,label\n1,private-value\n3,b\n", "x,y\n4,\n", "malformed"] {
            fs::write(&file, data).unwrap();
            run(&root, &["snapshot", "-m", "data"]);
        }
        let report = lineage(&root, &["graph", "profile", "2", "data.csv", "--from", "1"]);
        assert_eq!(report["delta"]["rows"], -1);
        assert_eq!(report["delta"]["columns"]["x"]["mean"], 2.0);
        assert_eq!(report["delta"]["columns"]["label"]["schema"], "removed");
        assert_eq!(report["current"]["columns"]["y"]["missing"], 1);
        assert!(!report.to_string().contains("private-value"));
        assert_eq!(
            lineage(&root, &["graph", "profile", "3", "data.csv"])["current"]["coverage"],
            "unknown"
        );
        assert_eq!(
            lineage(&root, &["graph", "profile", "1", "absent.csv"])["current"]["reason"],
            "missing"
        );
    }
}

#[test]
fn profile_bounds_and_sparse_records() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join("data.json"), r#"[{"x":1},{"y":true},{"x":null}]"#).unwrap();
    fs::write(root.join("large.csv"), "x\n".repeat(10002)).unwrap();
    fs::write(root.join("oversize.csv"), vec![b'a'; (2 << 20) + 1]).unwrap();
    run(&root, &["snapshot", "-m", "data"]);
    let report = lineage(&root, &["graph", "profile", "1", "data.json"]);
    assert_eq!(report["current"]["columns"]["y"]["missing"], 2);
    assert_eq!(report["current"]["columns"]["x"]["missing"], 2);
    let sample = lineage(
        &root,
        &["graph", "profile", "1", "large.csv", "--from", "1"],
    );
    assert_eq!(sample["current"]["coverage"], "partial");
    assert_eq!(sample["current"]["sampled_rows"], 10000);
    assert!(sample["delta"].is_null());
    assert_eq!(
        lineage(&root, &["graph", "profile", "1", "oversize.csv"])["current"]["reason"],
        "byte_limit"
    );
    fail(&root, &["graph", "profile", "1", ".env"], "sensitive");
}

#[test]
fn declarations_belong_only_to_the_selected_run() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","exit 7"]}"#,
    )
    .unwrap();
    fail(&root, &["run", "--intent", "  "], "declaration");
    fail(&root, &["run", "--agent", &"a".repeat(129)], "declaration");
    let failed = invoke(
        &root,
        &["run", "--agent", "analyst", "--intent", "check changes"],
    );
    assert_eq!(failed.status.code(), Some(7));
    assert_eq!(invoke(&root, &["run"]).status.code(), Some(7));
    let history = lineage(&root, &["--json", "log"]);
    let snapshots = history["snapshots"].as_array().unwrap();
    assert_eq!(snapshots.len(), 4);
    assert!(snapshots[0]["run"].get("declared").is_none());
    assert_eq!(
        snapshots[2]["run"]["declared"],
        serde_json::json!({"agent":"analyst","intent":"check changes"})
    );
}

#[test]
fn trace_distinguishes_observations_from_declarations() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join("data.csv"), "x\n1\n").unwrap();
    fs::write(root.join("other.json"), r#"{"secret":"unrelated"}"#).unwrap();
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","job.sh","private-argument"]}"#,
    )
    .unwrap();
    fs::write(
        root.join("job.sh"),
        "echo '{\"score\":3,\"private\":\"omit-this\"}' > metrics.json",
    )
    .unwrap();
    run(&root, &["run", "--intent", "baseline"]);
    fs::write(
        root.join("job.sh"),
        "echo '{\"score\":1}' > metrics.json; exit 4",
    )
    .unwrap();
    assert_eq!(invoke(&root, &["run"]).status.code(), Some(4));
    let args = [
        "graph",
        "trace",
        "2",
        "4",
        "--dataset",
        "data.csv",
        "--code",
        "job.sh",
        "--metric",
        "metrics.json",
        "--pointer",
        "/score",
    ];
    let report = lineage(&root, &args);
    assert_eq!(report["metric_delta"], -2.0);
    assert_eq!(report["code_changed"], true);
    assert_eq!(report["current"]["exit_code"], 4);
    assert_eq!(report["baseline"]["declared"]["intent"], "baseline");
    assert!(report["current"]["declared"].is_null());
    assert!(report["current"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "metric" && e["snapshot"] == 4));
    for hidden in ["omit-this", "unrelated", "private-argument", "other.json"] {
        assert!(!report.to_string().contains(hidden))
    }
    let human = run(&root, &[&args[..], &["--human"]].concat());
    assert!(human.contains("exit 4") && human.contains("baseline"));
    let mut bad = args;
    bad[2] = "1";
    fail(&root, &bad, "after snapshot");
    bad = args;
    bad[11] = "/unknown";
    assert!(lineage(&root, &bad)["metric_delta"].is_null());
}

#[test]
fn trace_reports_stale_and_unavailable_metrics() {
    let (_scratch, root) = fixture();
    init_v2(&root);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["sh","-c","exit 1"]}"#,
    )
    .unwrap();
    fs::write(root.join("data.json"), "[]").unwrap();
    let trace = |to: &str| {
        lineage(
            &root,
            &[
                "--json",
                "graph",
                "trace",
                "2",
                to,
                "--dataset",
                "data.json",
                "--code",
                "onedp.json",
                "--metric",
                "score.json",
                "--pointer",
                "/value",
            ],
        )
    };
    for (i, data) in [
        r#"{"value":7}"#.to_owned(),
        "invalid".into(),
        " ".repeat(262145),
    ]
    .iter()
    .enumerate()
    {
        fs::write(root.join("score.json"), data).unwrap();
        assert_eq!(invoke(&root, &["run"]).status.code(), Some(1));
        let report = trace(&((i + 1) * 2).to_string());
        assert_eq!(report["current"]["metric_file_changed"], false);
        if i > 0 {
            assert!(report["metric_delta"].is_null());
            let edges = report["current"]["edges"].as_array().unwrap();
            let metric = edges.iter().find(|edge| edge["kind"] == "metric").unwrap();
            assert_eq!(
                metric["unknown_reason"],
                if i == 1 { "invalid_json" } else { "byte_limit" }
            );
        }
    }
}

const TRACE_ARGS: &[&str] = &[
    "graph",
    "trace",
    "2",
    "4",
    "--code",
    "onedp.json",
    "--dataset",
    "data.json",
    "--metric",
    "m.json",
    "--pointer",
    "/score",
];

fn trace_fixture() -> (TempDir, PathBuf) {
    let (scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(root.join("onedp.json"), r#"{"command":["true"]}"#).unwrap();
    fs::write(
        root.join("m.json"),
        r#"{"score":1,"nested":{"score":1},"~a/b":1}"#,
    )
    .unwrap();
    fs::write(root.join("data.json"), r#"[{"x":1}]"#).unwrap();
    run(&root, &["run"]);
    run(&root, &["run"]);
    (scratch, root)
}

#[test]
fn trace_output_flags_conflict_in_either_order() {
    let (_scratch, root) = trace_fixture();
    for args in [
        [&["--json"], TRACE_ARGS, &["--human"]].concat(),
        [TRACE_ARGS, &["--human", "--json"]].concat(),
    ] {
        let output = invoke(&root, &args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["kind"], "usage");
    }
}

#[test]
fn profile_closed_pipe() {
    let (_scratch, root) = trace_fixture();
    assert_closed_pipe(&root, &["graph", "profile", "4", "data.json"]);
}

#[test]
fn trace_closed_pipe() {
    let (_scratch, root) = trace_fixture();
    assert_closed_pipe(&root, TRACE_ARGS);
    assert_closed_pipe(&root, &[TRACE_ARGS, &["--human"]].concat());
}

#[test]
fn trace_pointer_escapes() {
    let (_scratch, root) = trace_fixture();
    let mut args = TRACE_ARGS.to_vec();
    for pointer in ["/~2", "/abc~"] {
        args[11] = pointer;
        fail(&root, &args, "pointer");
    }
    args[11] = "/~0a~1b";
    assert_eq!(lineage(&root, &args)["metric_delta"], 0.0);
}

#[test]
fn duplicate_keys_invalidate_only_the_affected_observation() {
    let (_scratch, root) = trace_fixture();
    for (id, metric, pointer, data) in [
        (
            "6",
            r#"{"score":1,"score":8}"#,
            "/score",
            r#"[{"x":1,"x":9}]"#,
        ),
        (
            "8",
            r#"{"nested":{"score":1,"\u0073core":8}}"#,
            "/nested/score",
            r#"[{"x":[{"a":1,"a":2}]}]"#,
        ),
    ] {
        fs::write(root.join("m.json"), metric).unwrap();
        fs::write(root.join("data.json"), data).unwrap();
        run(&root, &["run"]);
        let mut args = TRACE_ARGS.to_vec();
        args[3] = id;
        args[11] = pointer;
        let report = lineage(&root, &args);
        assert!(report["metric_delta"].is_null());
        assert_eq!(report["profiles"]["current"]["coverage"], "unknown");
        assert_eq!(report["profiles"]["baseline"]["coverage"], "complete");
        assert!(report["profiles"]["delta"].is_null());
    }
}

fn preview_entry<'a>(preview: &'a Value, path: &str) -> &'a Value {
    preview["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == path)
        .unwrap_or_else(|| panic!("missing {path}"))
}

#[test]
fn preview_explains_selection_and_matches_restored_bytes() {
    let (scratch, root) = fixture();
    fail(&root, &["preview"], "no pipeline");
    assert!(!root.join(".onedp").exists());
    run(&root, &["init"]);
    for dir in ["nested", "skip", "sub", ".git/info"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    run(&root.join("nested"), &["init"]);
    fs::write(root.join("onedp.json"), r#"{"include":["force.tmp","skip/wanted"],"exclude":["*.omit","force.tmp","!rescue.omit"]}"#).unwrap();
    fs::write(root.join(".git/info/exclude"), "local\n").unwrap();
    fs::write(root.join(".gitignore"), "*.tmp\n*.omit\nskip/\n").unwrap();
    fs::write(root.join(".onedpignore"), "*.log\n").unwrap();
    fs::write(root.join("sub/.onedpignore"), "!keep.log\n").unwrap();
    fs::write(root.join("sub/.gitignore"), "!keep.tmp\n").unwrap();
    symlink(&root, root.join("cycle")).unwrap();
    for path in [
        "input",
        "local",
        "force.tmp",
        "skip/wanted",
        "sub/keep.tmp",
        "sub/keep.log",
        "sub/drop.log",
        "drop.tmp",
        "drop.omit",
        "rescue.omit",
        "nested/inside",
    ] {
        fs::write(root.join(path), path).unwrap();
    }
    let report = lineage(&root.join("sub"), &["preview", "--json"]);
    assert_eq!(report, lineage(&root, &["--json", "preview"]));
    assert_eq!(report["schema_version"], 1);
    let human = run(&root, &["preview"]);
    for (path, action, reason) in [
        ("input", "include", "default"),
        ("force.tmp", "include", "config_include"),
        ("drop.omit", "exclude", "config_exclude"),
        ("rescue.omit", "include", "config_exclude_negation"),
        ("drop.tmp", "exclude", "gitignore"),
        ("sub/keep.tmp", "include", "gitignore_negation"),
        ("sub/keep.log", "include", "onedpignore_negation"),
        ("sub/drop.log", "exclude", "onedpignore"),
        ("local", "exclude", "git_info_exclude"),
        ("skip", "prune", "gitignore"),
        ("nested", "prune", "nested_pipeline"),
        (".git", "prune", "reserved"),
        (".onedp", "prune", "reserved"),
        ("cycle", "exclude", "symlink"),
    ] {
        let entry = preview_entry(&report, path);
        assert_eq!(entry["action"], action, "{path}");
        assert_eq!(entry["reason"], reason, "{path}");
        assert!(
            human.contains(&format!("{action}\t{path:?}\t{reason}")),
            "{human}"
        );
    }
    assert!(!human.contains("skip/wanted") && !human.contains("nested/inside"));
    let entries = report["entries"].as_array().unwrap();
    assert!(entries
        .windows(2)
        .all(|w| w[0]["path"].as_str() < w[1]["path"].as_str()));
    assert_eq!(run(&root, &["snapshot"]), "1\n");
    let saved = lineage(&root, &["lineage", "1"]);
    let files = saved["files"].as_object().unwrap();
    let restored = scratch.path().join("recovered");
    run(&root, &["restore", "1", "--to", restored.to_str().unwrap()]);
    let mut total = 0;
    let mut count = 0;
    for entry in entries.iter().filter(|e| e["action"] == "include") {
        let path = entry["path"].as_str().unwrap();
        let original = fs::read(root.join(path)).unwrap();
        assert_eq!(fs::read(restored.join(path)).unwrap(), original);
        assert_eq!(entry["size"], original.len());
        assert_eq!(files[path]["size"], entry["size"]);
        total += original.len();
        count += 1;
    }
    assert_eq!(files.len(), count);
    assert_eq!(report["files"], count);
    assert_eq!(report["bytes"], total);
}

#[test]
fn preview_does_not_write_or_execute_and_capture_rechecks_swapped_paths() {
    fn inventory(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime, Vec<u8>)> {
        let mut result = Vec::new();
        for item in fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            let metadata = path.symlink_metadata().unwrap();
            let bytes = if metadata.is_dir() {
                result.extend(inventory(&path));
                Vec::new()
            } else {
                fs::read(&path).unwrap()
            };
            result.push((path, metadata.modified().unwrap(), bytes));
        }
        result.sort();
        result
    }
    let (scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["touch","unexpected"]}"#,
    )
    .unwrap();
    fs::write(root.join("file"), "input").unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("dir/input"), "input").unwrap();
    run(&root, &["snapshot"]);
    fs::write(root.join(".onedp/packs/pending"), "untouched").unwrap();
    let original = inventory(scratch.path());
    let preview = lineage(&root, &["--json", "preview"]);
    assert_eq!(preview_entry(&preview, "file")["action"], "include");
    assert_eq!(preview_entry(&preview, "dir/input")["action"], "include");
    assert_closed_pipe(&root, &["preview", "--json"]);
    assert_closed_pipe(&root, &["preview"]);
    assert_eq!(inventory(scratch.path()), original);
    for name in ["file", "dir"] {
        let external = scratch.path().join(name);
        fs::rename(root.join(name), &external).unwrap();
        symlink(external, root.join(name)).unwrap();
    }
    assert_eq!(run(&root, &["snapshot"]), "2\n");
    let saved = lineage(&root, &["lineage", "2"]);
    assert!(saved["files"]["file"].is_null() && saved["files"]["dir/input"].is_null());
}

#[test]
fn preview_and_capture_require_separate_authorization_for_selected_secrets() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["touch","ran"],"include":[".env"]}"#,
    )
    .unwrap();
    fs::write(root.join(".gitignore"), ".env\n*.key\n*.pem\n").unwrap();
    fs::write(root.join(".onedpignore"), "!test.key\n").unwrap();
    for name in [".env", "test.key", "ignored.pem"] {
        fs::write(root.join(name), "SYNTHETIC_PRIVATE_VALUE").unwrap();
    }
    for args in [
        &["preview", "--json"][..],
        &["--json", "snapshot"],
        &["run", "--json"],
    ] {
        let out = invoke(&root, args);
        assert_eq!(out.status.code(), Some(3));
        for output in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(output).contains("SYNTHETIC_PRIVATE_VALUE"));
        }
        let error: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(error["error"]["kind"], "refused");
        if args[0] == "preview" {
            let report: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(report["refused"], 2);
            for name in [".env", "test.key"] {
                let entry = preview_entry(&report, name);
                assert_eq!(entry["action"], "refuse");
                assert_eq!(entry["likely_secret"], true);
            }
        } else if args[0] == "run" {
            assert_eq!(error["error"]["run"]["phase"], "before");
            assert!(error["error"]["run"]["before"].is_null());
        }
    }
    assert!(!root.join("ran").exists());
    assert!(run(&root, &["log"]).is_empty());
    let report = lineage(&root, &["preview", "--json", "--allow-secret"]);
    assert!(!report.to_string().contains("SYNTHETIC_PRIVATE_VALUE"));
    assert_eq!(preview_entry(&report, ".env")["action"], "include");
    assert_eq!(preview_entry(&report, "test.key")["likely_secret"], true);
    assert_eq!(preview_entry(&report, "ignored.pem")["action"], "exclude");
    fail(&root, &["snapshot"], "likely secret");
    run(&root, &["run", "--allow-secret"]);
    for id in ["1", "2"] {
        let saved = lineage(&root, &["lineage", id]);
        assert!(saved["files"][".env"].is_object());
        assert!(saved["files"]["test.key"].is_object());
        assert!(saved["files"]["ignored.pem"].is_null());
    }
}

#[test]
fn malformed_policy_diagnostics_do_not_quote_values() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    for config in [
        r#"{"command":"SYNTHETIC_VALUE"}"#,
        r#"{"include":["{SYNTHETIC_VALUE"]}"#,
    ] {
        fs::write(root.join("onedp.json"), config).unwrap();
        for command in ["preview", "snapshot", "run"] {
            let out = invoke(&root, &[command, "--json"]);
            assert_eq!(out.status.code(), Some(1));
            assert!(out.stdout.is_empty());
            assert!(!String::from_utf8_lossy(&out.stderr).contains("SYNTHETIC_VALUE"));
        }
    }
}

#[test]
fn preview_checks_metadata_limits_and_recovers_without_a_save() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    let overhead = lineage(&root, &["preview", "--json"])["bytes"]
        .as_u64()
        .unwrap();
    let limit = 256 << 20;
    for n in 0..4 {
        File::create(root.join(n.to_string()))
            .unwrap()
            .set_len(if n == 0 { limit - overhead } else { limit })
            .unwrap();
    }
    assert_eq!(lineage(&root, &["preview", "--json"])["bytes"], 1 << 30);
    fs::write(root.join("extra"), "x").unwrap();
    fail(&root, &["preview", "--json"], "1 GiB tree");
    fs::remove_file(root.join("extra")).unwrap();
    for n in 0..4 {
        fs::remove_file(root.join(n.to_string())).unwrap();
    }
    File::create(root.join("large"))
        .unwrap()
        .set_len(limit + 1)
        .unwrap();
    for cmd in ["preview", "snapshot"] {
        fail(&root, &[cmd, "--json"], "256 MiB");
    }
    fs::remove_file(root.join("large")).unwrap();
    let deep = root.join("x/".repeat(64));
    fs::create_dir_all(&deep).unwrap();
    run(&root, &["preview"]);
    fs::create_dir(deep.join("x")).unwrap();
    for cmd in ["preview", "snapshot"] {
        fail(&root, &[cmd], "64 levels");
    }
    fs::remove_dir(deep.join("x")).unwrap();
    assert_eq!(run(&root, &["snapshot"]), "1\n");
}

#[test]
fn json_distinguishes_child_failure_from_capture_failure_and_graph_warnings() {
    let (scratch, root) = fixture();
    run(&root, &["init", "--graph"]);
    fs::create_dir(root.join(".onedp/graph.sqlite3")).unwrap();
    let snapshot = lineage(&root, &["snapshot", "--json"]);
    assert_eq!(snapshot["graph_warnings"], serde_json::json!([1]));
    let config = |script: &str| {
        fs::write(root.join("onedp.json"), serde_json::json!({
            "command": ["sh", "-c", format!("printf x >> count; printf noise; printf diagnostic >&2; {script}")],
            "include": ["server.key"]
        }).to_string()).unwrap()
    };
    config("exit 3");
    let child = invoke(&root, &["--json", "run"]);
    assert_eq!(child.status.code(), Some(3));
    let report: Value = serde_json::from_slice(&child.stdout).unwrap();
    assert_eq!(report["exit_code"], 3);
    assert_eq!(report["ok"], false);
    assert_eq!(report["before"], 2);
    assert_eq!(report["after"], 3);
    assert_eq!(report["graph_warnings"], serde_json::json!([2, 3]));
    assert!(String::from_utf8_lossy(&child.stderr).contains("noisediagnostic"));
    assert_eq!(fs::read(root.join("count")).unwrap(), b"x");

    config("kill -TERM $$");
    let signal = invoke(&root, &["run", "--json"]);
    assert_eq!(signal.status.code(), Some(143));
    let report: Value = serde_json::from_slice(&signal.stdout).unwrap();
    assert_eq!(report["exit_code"], 143);
    assert_eq!(report["after"], 5);
    assert_eq!(fs::read(root.join("count")).unwrap(), b"xx");

    config("printf SYNTHETIC_PRIVATE_VALUE > server.key");
    let refused = invoke(&root, &["run", "--json"]);
    assert_eq!(refused.status.code(), Some(3));
    assert!(refused.stdout.is_empty());
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert!(stderr.contains("noisediagnostic\n"));
    assert!(!stderr.contains("SYNTHETIC_PRIVATE_VALUE"));
    let report: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(report["error"]["kind"], "refused");
    let failure = &report["error"]["run"];
    assert_eq!(failure["phase"], "after");
    assert_eq!(failure["before"], 6);
    assert_eq!(failure["exit_code"], 0);
    assert_eq!(failure["graph_warnings"], serde_json::json!([6]));
    assert_eq!(fs::read(root.join("count")).unwrap(), b"xxx");
    assert_eq!(lineage(&root, &["lineage"])["snapshot"]["id"], 6);
    run(&root, &["restore", "6", "--to", "../before"]);
    assert_eq!(
        fs::read(scratch.path().join("before/count")).unwrap(),
        b"xx"
    );
    assert!(!scratch.path().join("before/server.key").exists());
}

#[test]
fn json_reports_before_id_on_launch_failure_without_echoing_command() {
    let (_scratch, root) = fixture();
    run(&root, &["init"]);
    fs::write(
        root.join("onedp.json"),
        r#"{"command":["./MISSING_PRIVATE_COMMAND"]}"#,
    )
    .unwrap();
    let output = invoke(&root, &["run", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(!error.to_string().contains("MISSING_PRIVATE_COMMAND"));
    assert_eq!(error["error"]["run"]["phase"], "launch");
    assert_eq!(error["error"]["run"]["before"], 1);
    assert!(error["error"]["run"]["exit_code"].is_null());
}

#[test]
fn run_timeout_kills_process_group_and_captures_after_snapshot() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    let out = invoke(
        &root,
        &[
            "--json",
            "run",
            "--timeout",
            "1",
            "--",
            "sh",
            "-c",
            "echo partial > out.txt; (sleep 60) & echo $! > child.pid; wait",
        ],
    );
    assert_eq!(out.status.code(), Some(124));
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["before"], 1);
    assert_eq!(body["after"], 2);
    assert_eq!(body["exit_code"], 124);
    assert_eq!(body["ok"], false);
    assert_eq!(body["timed_out"], true);
    assert_eq!(body["timeout_secs"], 1);

    // Lineage records timed_out and the after snapshot captured partial output.
    let lin = lineage(&root, &["lineage", "2"]);
    assert_eq!(lin["snapshot"]["run"]["timed_out"], true);
    assert_eq!(lin["snapshot"]["run"]["timeout_secs"], 1);
    assert!(lin["files"]["out.txt"].is_object());

    // Verify grandchild process in the process group was terminated.
    let pid: i32 = fs::read_to_string(root.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(100));
    let alive = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .unwrap()
        .success();
    assert!(
        !alive,
        "grandchild pid {pid} should have been killed with process group"
    );
}

#[test]
fn run_one_off_command_records_lineage_and_respects_json_boundary() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    let before_cfg = fs::read_to_string(root.join("onedp.json")).unwrap();

    // --json before `--` belongs to onedp; --json after `--` belongs to the child command.
    let out = invoke(
        &root,
        &[
            "--json",
            "run",
            "--agent",
            "tester",
            "--intent",
            "stage2",
            "--",
            "sh",
            "-c",
            r#"printf '%s' "$1" > stage.txt"#,
            "_",
            "--json",
        ],
    );
    assert!(out.status.success());
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["timed_out"], false);
    assert_eq!(
        fs::read_to_string(root.join("stage.txt")).unwrap(),
        "--json"
    );
    assert_eq!(
        fs::read_to_string(root.join("onedp.json")).unwrap(),
        before_cfg
    );

    let lin = lineage(&root, &["lineage", "2"]);
    assert_eq!(lin["snapshot"]["run"]["command"][0], "sh");
    assert_eq!(lin["snapshot"]["run"]["command"][4], "--json");

    // Without --json before `--`, passing --json after `--` does NOT enable onedp JSON mode.
    let human = run(
        &root,
        &["run", "--", "sh", "-c", "echo ok > h.txt", "_", "--json"],
    );
    assert_eq!(human, "Snapshot 4\n");

    // --timeout 0 is rejected as usage error (exit 2).
    let bad = invoke(&root, &["--json", "run", "--timeout", "0", "--", "true"]);
    assert_eq!(bad.status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn run_without_timeout_keeps_the_callers_process_group() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    run(
        &root,
        &[
            "run",
            "--",
            "sh",
            "-c",
            "ps -o pgid= -p $$ | tr -d ' ' > child.pgid; ps -o pgid= -p $PPID | tr -d ' ' > parent.pgid",
        ],
    );
    assert_eq!(
        fs::read_to_string(root.join("child.pgid")).unwrap(),
        fs::read_to_string(root.join("parent.pgid")).unwrap()
    );
}

#[cfg(unix)]
#[test]
fn timeout_interrupt_stops_the_child_process_group() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_onedp"))
        .current_dir(&root)
        .args([
            "run",
            "--timeout",
            "30",
            "--",
            "sh",
            "-c",
            "sleep 30 & echo $! > grand.pid; echo $$ > child.pid; wait",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !root.join("grand.pid").exists() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let exit = child.wait().unwrap();
    assert_eq!(exit.code(), Some(143));
    std::thread::sleep(std::time::Duration::from_millis(100));
    for name in ["child.pid", "grand.pid"] {
        let pid = fs::read_to_string(root.join(name)).unwrap();
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .status()
            .unwrap()
            .success();
        assert!(!alive, "{name} {pid} still alive");
    }
}

#[test]
fn timeout_above_one_week_is_a_usage_error() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    let output = invoke(&root, &["run", "--timeout", "604801", "--", "true"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--timeout must be at most"));
}

#[test]
fn json_errors_emit_specific_reasons_and_safe_hints() {
    let (_scratch, root) = fixture();

    let check =
        |dir: &Path, args: &[&str], code: i32, kind: &str, reason: &str, want_hint: bool| {
            let out = invoke(dir, args);
            assert_eq!(out.status.code(), Some(code), "args={args:?}");
            if args.first() != Some(&"preview") {
                assert!(out.stdout.is_empty(), "args={args:?}");
            }
            let err: Value = serde_json::from_slice(&out.stderr).unwrap();
            assert_eq!(err["schema_version"], 1);
            assert_eq!(err["error"]["code"], code);
            assert_eq!(err["error"]["kind"], kind);
            assert_eq!(err["error"]["reason"], reason, "args={args:?} err={err}");
            if want_hint {
                let hint = err["error"]["hint"]
                    .as_str()
                    .expect("expected hint for error");
                assert!(
                    !hint.contains("--allow-secret"),
                    "hint must never suggest --allow-secret: {hint}"
                );
                assert!(
                    !hint.contains("onedp run"),
                    "hint must never suggest rerunning a command: {hint}"
                );
            }
            err
        };

    check(
        &root,
        &["status", "--json"],
        1,
        "error",
        "not_initialized",
        true,
    );
    check(
        &root,
        &["--json", "status", "--nope"],
        2,
        "usage",
        "invalid_usage",
        false,
    );

    run(&root, &["init", "--no-graph"]);
    check(
        &root,
        &["restore", "--json"],
        1,
        "error",
        "no_snapshots",
        true,
    );
    check(
        &root,
        &["run", "--json"],
        1,
        "error",
        "missing_command",
        true,
    );

    fs::write(root.join("data.csv"), "id\n1\n").unwrap();
    run(&root, &["snapshot", "-m", "v1"]);

    check(
        &root,
        &["diff", "99", "--json"],
        1,
        "error",
        "snapshot_not_found",
        true,
    );
    check(
        &root,
        &["lineage", "99", "--json"],
        1,
        "error",
        "snapshot_not_found",
        true,
    );

    let target = root.parent().unwrap().join("missing-file-out");
    check(
        &root,
        &[
            "restore",
            "1",
            "--path",
            "nope.csv",
            "--to",
            target.to_str().unwrap(),
            "--json",
        ],
        1,
        "error",
        "file_not_found",
        true,
    );

    let existing = root.parent().unwrap().join("already-exists");
    fs::write(&existing, "occupied").unwrap();
    check(
        &root,
        &["restore", "1", "--to", existing.to_str().unwrap(), "--json"],
        1,
        "error",
        "destination_exists",
        true,
    );

    check(
        &root,
        &[
            "restore",
            "1",
            "--to",
            root.join("inside-restore").to_str().unwrap(),
            "--json",
        ],
        1,
        "error",
        "restore_inside_pipeline",
        true,
    );

    fs::write(root.join(".env"), "API_KEY=secret\n").unwrap();
    check(
        &root,
        &["preview", "--json"],
        3,
        "refused",
        "likely_secret",
        true,
    );
    check(
        &root,
        &["snapshot", "--json"],
        3,
        "refused",
        "likely_secret",
        true,
    );
    fs::remove_file(root.join(".env")).unwrap();

    fs::write(root.join("onedp.json"), "{not-json").unwrap();
    check(
        &root,
        &["preview", "--json"],
        1,
        "error",
        "invalid_config",
        false,
    );
}

#[test]
fn show_and_text_diff_verify_bytes_across_formats_and_enforce_guards() {
    // Test formats 1 (legacy), 2 (packs), and 3 (merkle + packs).
    for format in [1, 2, 3] {
        let (_scratch, root) = fixture();
        match format {
            1 => init_v1(&root),
            2 => init_v2(&root),
            _ => {
                run(&root, &["init", "--no-graph"]);
            }
        }
        fs::write(root.join("process.py"), "x = 1\ny = 2\n").unwrap();
        fs::write(root.join("bin.dat"), b"\x00\x01\x02").unwrap();
        fs::write(root.join("big.txt"), "a".repeat(200)).unwrap();
        fs::write(root.join(".env"), "TOKEN=abc\n").unwrap();
        run(&root, &["snapshot", "--allow-secret", "-m", "v1"]);

        // Human show
        let shown = run(&root, &["show", "1", "process.py"]);
        assert_eq!(shown, "x = 1\ny = 2\n", "format={format}");

        // JSON show
        let shown_json: Value =
            serde_json::from_str(&run(&root, &["show", "1", "process.py", "--json"])).unwrap();
        assert_eq!(shown_json["schema_version"], 1);
        assert_eq!(shown_json["snapshot"], 1);
        assert_eq!(shown_json["path"], "process.py");
        assert_eq!(shown_json["content"], "x = 1\ny = 2\n");

        // Secret refused by default, allowed with --allow-secret
        let secret_out = invoke(&root, &["show", "1", ".env", "--json"]);
        assert_eq!(secret_out.status.code(), Some(3));
        let secret_err: Value = serde_json::from_slice(&secret_out.stderr).unwrap();
        assert_eq!(secret_err["error"]["reason"], "likely_secret");
        assert!(!secret_err["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("--allow-secret"));
        assert_eq!(
            run(&root, &["show", "1", ".env", "--allow-secret"]),
            "TOKEN=abc\n"
        );

        // Binary refused
        let bin_out = invoke(&root, &["show", "1", "bin.dat", "--json"]);
        assert_eq!(bin_out.status.code(), Some(1));
        let bin_err: Value = serde_json::from_slice(&bin_out.stderr).unwrap();
        assert_eq!(bin_err["error"]["reason"], "binary_file");

        // Oversized refused
        let big_out = invoke(
            &root,
            &["show", "1", "big.txt", "--max-bytes", "64", "--json"],
        );
        assert_eq!(big_out.status.code(), Some(1));
        let big_err: Value = serde_json::from_slice(&big_out.stderr).unwrap();
        assert_eq!(big_err["error"]["reason"], "file_too_large");

        // Missing file
        let miss_out = invoke(&root, &["show", "1", "missing.py", "--json"]);
        assert_eq!(miss_out.status.code(), Some(1));
        let miss_err: Value = serde_json::from_slice(&miss_out.stderr).unwrap();
        assert_eq!(miss_err["error"]["reason"], "file_not_found");

        // Text diff between snapshots and against working tree
        fs::write(root.join("process.py"), "x = 1\ny = 3\n").unwrap();
        let live_diff = run(&root, &["diff", "--text", "--path", "process.py"]);
        assert!(live_diff.contains("-y = 2\n"));
        assert!(live_diff.contains("+y = 3\n"));

        fs::write(root.join("added.txt"), "hello\n").unwrap();
        run(&root, &["snapshot", "--allow-secret", "-m", "v2"]);
        let snap_diff: Value = serde_json::from_str(&run(
            &root,
            &["diff", "1", "2", "--text", "--path", "process.py", "--json"],
        ))
        .unwrap();
        assert_eq!(snap_diff["kind"], "modified");
        assert!(snap_diff["diff"].as_str().unwrap().contains("+y = 3\n"));

        let add_diff: Value = serde_json::from_str(&run(
            &root,
            &["diff", "1", "2", "--text", "--path", "added.txt", "--json"],
        ))
        .unwrap();
        assert_eq!(add_diff["kind"], "added");
        assert!(add_diff["diff"].as_str().unwrap().contains("+hello\n"));

        // Secret refused in diff --text too
        let diff_secret = invoke(
            &root,
            &["diff", "1", "2", "--text", "--path", ".env", "--json"],
        );
        assert_eq!(diff_secret.status.code(), Some(3));
    }
}

#[test]
fn show_rejects_corrupt_stored_bytes() {
    let (_scratch, root) = fixture();
    init_v1(&root);
    fs::write(root.join("note.txt"), "good\n").unwrap();
    run(&root, &["snapshot", "-m", "v1"]);
    let db = rusqlite::Connection::open(root.join(".onedp/history.sqlite3")).unwrap();
    db.execute("UPDATE objects SET content = CAST('evil\n' AS BLOB)", [])
        .unwrap();
    let out = invoke(&root, &["show", "1", "note.txt"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}

#[test]
fn output_caps_truncate_with_totals_and_never_hide_refusals() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    run(&root, &["snapshot", "-m", "empty"]);

    // Create 115 files plus a refused secret that sorts after the first 100 files.
    for i in 0..115 {
        fs::write(root.join(format!("a_{i:03}.txt")), format!("v{i}\n")).unwrap();
    }
    fs::write(root.join("z_service_account.json"), "{}").unwrap();

    // Preview defaults to the full schema-1 listing. --limit is opt-in and never hides refusals.
    let prev_default = invoke(&root, &["preview", "--json"]);
    assert_eq!(prev_default.status.code(), Some(3));
    let prev_default: Value = serde_json::from_slice(&prev_default.stdout).unwrap();
    assert_eq!(prev_default["truncated"], false);
    assert_eq!(
        prev_default["entries"].as_array().unwrap().len() as u64,
        prev_default["total_entries"].as_u64().unwrap()
    );

    let prev_out = invoke(&root, &["preview", "--limit", "100", "--json"]);
    assert_eq!(prev_out.status.code(), Some(3));
    let prev: Value = serde_json::from_slice(&prev_out.stdout).unwrap();
    assert_eq!(prev["truncated"], true);
    assert_eq!(prev["refused"], 1);
    assert!(prev["total_entries"].as_u64().unwrap() >= 116);
    let entries = prev["entries"].as_array().unwrap();
    assert!(entries.len() >= 100);
    assert!(
        entries
            .iter()
            .any(|e| e["path"] == "z_service_account.json" && e["action"] == "refuse"),
        "refused secret must not be hidden by preview cap"
    );
    let next_after = prev["next_after"].as_str().unwrap().to_owned();
    let page2 = invoke(
        &root,
        &[
            "preview",
            "--limit",
            "100",
            "--after",
            &next_after,
            "--json",
        ],
    );
    assert_eq!(page2.status.code(), Some(3));
    let page2: Value = serde_json::from_slice(&page2.stdout).unwrap();
    let page2_entries = page2["entries"].as_array().unwrap();
    assert!(!page2_entries.is_empty());
    assert!(page2_entries
        .iter()
        .all(|e| e["path"].as_str().unwrap() > next_after.as_str()));
    assert!(
        page2_entries
            .iter()
            .any(|e| e["path"] == "z_service_account.json" && e["action"] == "refuse"),
        "second preview page must still include the refused secret"
    );

    // Preview without --limit returns every entry.
    let prev_all_out = invoke(&root, &["preview", "--json"]);
    assert_eq!(prev_all_out.status.code(), Some(3));
    let prev_all: Value = serde_json::from_slice(&prev_all_out.stdout).unwrap();
    assert_eq!(prev_all["truncated"], false);
    assert_eq!(
        prev_all["entries"].as_array().unwrap().len() as u64,
        prev_all["total_entries"].as_u64().unwrap()
    );

    fs::remove_file(root.join("z_service_account.json")).unwrap();

    // Status defaults to the full change list. --limit opts into the cap.
    let st_default: Value = serde_json::from_str(&run(&root, &["status", "--json"])).unwrap();
    assert_eq!(st_default["truncated"], false);
    assert_eq!(st_default["changes"].as_array().unwrap().len(), 115);

    let st: Value =
        serde_json::from_str(&run(&root, &["status", "--limit", "100", "--json"])).unwrap();
    assert_eq!(st["clean"], false);
    assert_eq!(st["total"], 115);
    assert_eq!(st["truncated"], true);
    assert_eq!(st["changes"].as_array().unwrap().len(), 100);
    let next_after = st["next_after"].as_str().unwrap().to_owned();

    let st2: Value = serde_json::from_str(&run(
        &root,
        &["status", "--limit", "100", "--after", &next_after, "--json"],
    ))
    .unwrap();
    assert_eq!(st2["clean"], false);
    assert_eq!(st2["total"], 115);
    assert_eq!(st2["truncated"], false);
    assert_eq!(st2["changes"].as_array().unwrap().len(), 15);

    // Even when --after skips past all entries, clean must still reflect the full tree (false).
    let st_past: Value =
        serde_json::from_str(&run(&root, &["status", "--after", "zzz", "--json"])).unwrap();
    assert_eq!(st_past["clean"], false);
    assert_eq!(st_past["total"], 115);
    assert_eq!(st_past["changes"].as_array().unwrap().len(), 0);

    // Status without --limit returns all 115.
    let st_all: Value = serde_json::from_str(&run(&root, &["status", "--json"])).unwrap();
    assert_eq!(st_all["truncated"], false);
    assert_eq!(st_all["changes"].as_array().unwrap().len(), 115);

    run(&root, &["snapshot", "-m", "v2"]);

    // Diff defaults to every change. --limit opts into the cap.
    let d_default: Value =
        serde_json::from_str(&run(&root, &["diff", "1", "2", "--json"])).unwrap();
    assert_eq!(d_default["truncated"], false);
    assert_eq!(d_default["changes"].as_array().unwrap().len(), 115);

    let d: Value =
        serde_json::from_str(&run(&root, &["diff", "1", "2", "--limit", "100", "--json"])).unwrap();
    assert_eq!(d["total"], 115);
    assert_eq!(d["truncated"], true);
    assert_eq!(d["changes"].as_array().unwrap().len(), 100);
    assert!(d["next_after"].as_str().is_some());

    let d_all: Value = serde_json::from_str(&run(&root, &["diff", "1", "2", "--json"])).unwrap();
    assert_eq!(d_all["total"], 115);
    assert_eq!(d_all["truncated"], false);
    assert_eq!(d_all["changes"].as_array().unwrap().len(), 115);
}

#[test]
fn text_diff_worst_case_stays_within_memory_limit() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    let old: String = (0..12_000).map(|i| format!("o{i}\n")).collect();
    let new: String = (0..12_000).map(|i| format!("n{i}\n")).collect();
    fs::write(root.join("big.txt"), old).unwrap();
    run(&root, &["snapshot", "-m", "old"]);
    fs::write(root.join("big.txt"), new).unwrap();
    run(&root, &["snapshot", "-m", "new"]);
    let output = Command::new("sh")
        .current_dir(&root)
        .args([
            "-c",
            "ulimit -v 2000000 2>/dev/null || true; exec \"$0\" diff 1 2 --text --path big.txt --max-bytes 1048576",
            env!("CARGO_BIN_EXE_onedp"),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let diff = String::from_utf8(output.stdout).unwrap();
    assert!(diff.contains("-o0\n"));
    assert!(diff.contains("+n11999\n"));
}

#[cfg(unix)]
#[test]
fn show_escapes_terminal_controls_only_on_a_tty() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    fs::write(root.join("esc.txt"), b"hello\x1b[31mRED\n").unwrap();
    run(&root, &["snapshot"]);
    let piped = invoke(&root, &["show", "1", "esc.txt"]);
    assert!(piped.status.success());
    assert_eq!(piped.stdout, b"hello\x1b[31mRED\n");

    if Command::new("script").arg("--version").output().is_err() {
        return;
    }
    let output = Command::new("script")
        .current_dir(&root)
        .args([
            "-q",
            "-c",
            &format!("{} show 1 esc.txt", env!("CARGO_BIN_EXE_onedp")),
            "/dev/null",
        ])
        .output()
        .unwrap();
    if !output.status.success() {
        return;
    }
    assert!(
        !output.stdout.contains(&0x1b),
        "tty output still contains ESC: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("\\u{1b}"));
}

#[test]
fn nul_argument_is_invalid_config_and_included_secret_hint_avoids_ignore() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    fs::write(
        root.join("onedp.json"),
        "{\"command\":[\"python3\",\"a\\u0000b\"]}\n",
    )
    .unwrap();
    let output = invoke(&root, &["run", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(err["error"]["reason"], "invalid_config");
    let message = err["error"]["message"].as_str().unwrap();
    assert!(
        !message.contains('\0'),
        "NUL leaked into message: {message:?}"
    );
    assert!(!message.contains("a\\u0000b"));

    fs::write(
        root.join("onedp.json"),
        "{\"command\":[],\"include\":[\".env\"]}\n",
    )
    .unwrap();
    fs::write(root.join(".env"), "SECRET=1\n").unwrap();
    fs::write(root.join(".onedpignore"), ".env\n").unwrap();
    for args in [&["preview", "--json"][..], &["snapshot", "--json"][..]] {
        let output = invoke(&root, args);
        assert_eq!(output.status.code(), Some(3), "args={args:?}");
        let err: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(err["error"]["reason"], "likely_secret");
        let hint = err["error"]["hint"].as_str().unwrap();
        assert!(
            hint.contains("winning include"),
            "hint should name the include: {hint}"
        );
        assert!(
            !hint.contains(".onedpignore"),
            "hint still suggests ignore: {hint}"
        );
        assert!(!hint.contains("--allow-secret"));
    }
}

#[cfg(unix)]
#[test]
fn working_text_does_not_follow_parent_symlinks_or_nested_pipelines() {
    let (scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    fs::write(root.join("note.txt"), "inside\n").unwrap();
    run(&root, &["snapshot", "-m", "base"]);

    let outside = scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("note.txt"), "OUTSIDE-SECRET-TEXT\n").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("linkdir")).unwrap();
    let escaped = invoke(&root, &["diff", "--text", "--path", "linkdir/note.txt"]);
    assert!(!escaped.status.success());
    assert!(!String::from_utf8_lossy(&escaped.stdout).contains("OUTSIDE-SECRET-TEXT"));

    let nested = root.join("nested");
    fs::create_dir(&nested).unwrap();
    run(&nested, &["init", "--no-graph"]);
    fs::write(nested.join("inner.txt"), "parent-copy\n").unwrap();
    let nested_diff = invoke(&root, &["diff", "--text", "--path", "nested/inner.txt"]);
    assert!(!nested_diff.status.success());
    assert!(!String::from_utf8_lossy(&nested_diff.stdout).contains("parent-copy"));

    fs::write(root.join("note.txt"), "inside changed\n").unwrap();
    let ok = invoke(&root, &["diff", "--text", "--path", "note.txt"]);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(String::from_utf8_lossy(&ok.stdout).contains("+inside changed"));
}

#[test]
fn text_above_hard_limit_hints_external_restore_only() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    fs::write(root.join("big.txt"), "x".repeat(1024 * 1024 + 10)).unwrap();
    run(&root, &["snapshot", "-m", "big"]);
    let output = invoke(&root, &["show", "1", "big.txt", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&output.stderr).unwrap();
    let hint = err["error"]["hint"].as_str().unwrap();
    assert_eq!(
        hint,
        "Restore the file to a fresh path outside the pipeline."
    );
    assert!(!hint.contains("--max-bytes"));
}

#[test]
fn empty_one_off_command_reports_missing_command() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    for args in [
        &["--json", "run", "--", ""][..],
        &["run", "--json", "--", ""][..],
    ] {
        let output = invoke(&root, args);
        assert_eq!(output.status.code(), Some(1), "args={args:?}");
        let err: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(err["error"]["reason"], "missing_command", "err={err}");
        assert_eq!(
            err["error"]["message"],
            "before capture failed: set command to an executable followed by its arguments"
        );
        assert_eq!(
            err["error"]["hint"],
            "Pass an executable and its arguments after --."
        );
        assert!(err["error"]["run"]["before"].is_null());
    }
    assert_eq!(run(&root, &["log"]).lines().count(), 0);
}

#[test]
fn timeout_survives_failed_after_capture_and_differs_from_exit_124() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    fs::write(
        root.join("hang.py"),
        "open('.env', 'w').close()\nimport time\ntime.sleep(30)\n",
    )
    .unwrap();
    let timed = invoke(
        &root,
        &[
            "--json",
            "run",
            "--timeout",
            "1",
            "--",
            "python3",
            "hang.py",
        ],
    );
    assert_eq!(timed.status.code(), Some(3));
    let err: Value = serde_json::from_slice(&timed.stderr).unwrap();
    assert_eq!(err["error"]["code"], 3);
    assert_eq!(err["error"]["run"]["phase"], "after");
    assert_eq!(err["error"]["run"]["exit_code"], 124);
    assert_eq!(err["error"]["run"]["timed_out"], true);
    assert_eq!(err["error"]["run"]["timeout_secs"], 1);
    assert!(err["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Inspect live outputs before retrying"));

    fs::remove_file(root.join(".env")).unwrap();
    fs::write(root.join("exit124.py"), "import sys\nsys.exit(124)\n").unwrap();
    let plain = invoke(
        &root,
        &[
            "--json",
            "run",
            "--timeout",
            "5",
            "--",
            "python3",
            "exit124.py",
        ],
    );
    assert_eq!(plain.status.code(), Some(124));
    let ok: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(ok["exit_code"], 124);
    assert_eq!(ok["timed_out"], false);

    fs::write(
        root.join("exit124.py"),
        "open('.env', 'w').close()\nimport sys\nsys.exit(124)\n",
    )
    .unwrap();
    let failed = invoke(
        &root,
        &[
            "--json",
            "run",
            "--timeout",
            "5",
            "--",
            "python3",
            "exit124.py",
        ],
    );
    assert_eq!(failed.status.code(), Some(3));
    let err: Value = serde_json::from_slice(&failed.stderr).unwrap();
    assert_eq!(err["error"]["run"]["exit_code"], 124);
    assert_ne!(err["error"]["run"]["timed_out"], true);
    assert!(err["error"]["run"].get("timeout_secs").is_none());
}

#[test]
fn skill_install_is_idempotent_and_guards_existing_files() {
    let (scratch, root) = fixture();
    let custom_dir = scratch.path().join("custom-skill");
    let bundled =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/onedp/SKILL.md"))
            .unwrap();

    // Works outside any initialized pipeline.
    let first: Value = serde_json::from_str(&run(
        &root,
        &[
            "skill",
            "install",
            "--dir",
            custom_dir.to_str().unwrap(),
            "--json",
        ],
    ))
    .unwrap();
    assert_eq!(first["schema_version"], 1);
    assert_eq!(first["status"], "installed");
    assert_eq!(first["version"], env!("CARGO_PKG_VERSION"));
    let installed_path = custom_dir.join("SKILL.md");
    assert_eq!(fs::read_to_string(&installed_path).unwrap(), bundled);

    // Second install is idempotent.
    let second: Value = serde_json::from_str(&run(
        &root,
        &[
            "skill",
            "install",
            "--dir",
            custom_dir.to_str().unwrap(),
            "--json",
        ],
    ))
    .unwrap();
    assert_eq!(second["status"], "unchanged");

    // Differing file is refused without --force (exit code 3).
    fs::write(&installed_path, "custom edits\n").unwrap();
    let refused = invoke(
        &root,
        &[
            "skill",
            "install",
            "--dir",
            custom_dir.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(refused.status.code(), Some(3));
    assert_eq!(
        fs::read_to_string(&installed_path).unwrap(),
        "custom edits\n"
    );

    // --force overwrites and reports updated.
    let forced: Value = serde_json::from_str(&run(
        &root,
        &[
            "skill",
            "install",
            "--dir",
            custom_dir.to_str().unwrap(),
            "--force",
            "--json",
        ],
    ))
    .unwrap();
    assert_eq!(forced["status"], "updated");
    assert_eq!(fs::read_to_string(&installed_path).unwrap(), bundled);

    // Default dir installs to $HOME/.agents/skills/onedp/SKILL.md.
    let fake_home = scratch.path().join("fake-home");
    fs::create_dir(&fake_home).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_onedp"))
        .current_dir(&root)
        .env("HOME", &fake_home)
        .args(["skill", "install"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        fs::read_to_string(fake_home.join(".agents/skills/onedp/SKILL.md")).unwrap(),
        bundled
    );
}

#[test]
fn preview_hint_uses_full_tree_and_zero_limit_returns_no_entries() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    fs::write(root.join(".env"), "SECRET=1\n").unwrap();
    fs::write(root.join("data.csv"), "id\n1\n").unwrap();
    fs::write(
        root.join("onedp.json"),
        "{\"command\":[],\"include\":[\".env\"]}\n",
    )
    .unwrap();

    let paged = invoke(
        &root,
        &["preview", "--after", "data.csv", "--limit", "1", "--json"],
    );
    assert_eq!(paged.status.code(), Some(3));
    let err: Value = serde_json::from_slice(&paged.stderr).unwrap();
    let hint = err["error"]["hint"].as_str().unwrap();
    assert!(hint.contains("winning include"), "hint={hint}");
    assert!(!hint.contains(".onedpignore"), "hint={hint}");

    run(&root, &["snapshot", "--allow-secret", "-m", "v1"]);
    fs::write(root.join("data.csv"), "id\n2\n").unwrap();
    fs::write(root.join("notes.txt"), "n\n").unwrap();
    // --limit 0 is accepted, as it was for diff and lineage before caps existed.
    // It returns no limited entries and exits 0 unless a refusal applies.
    let d0: Value = serde_json::from_str(&run(&root, &["diff", "--limit", "0", "--json"])).unwrap();
    assert_eq!(d0["changes"].as_array().unwrap().len(), 0);
    let lineage0 = run(&root, &["lineage", "--limit", "0"]);
    assert!(lineage0.contains("\"files\":{}"), "lineage0={lineage0}");

    // When entries remain, a zero page is truncated and next_after repeats the
    // input cursor, so a caller can resume there with a positive limit.
    for (args, cursor) in [
        (&["status", "--limit", "0", "--json"][..], ""),
        (
            &["status", "--after", "data.csv", "--limit", "0", "--json"][..],
            "data.csv",
        ),
        (&["diff", "--limit", "0", "--json"][..], ""),
    ] {
        let page: Value = serde_json::from_str(&run(&root, args)).unwrap();
        assert_eq!(
            page["changes"].as_array().unwrap().len(),
            0,
            "args={args:?}"
        );
        assert_eq!(page["truncated"], true, "args={args:?}");
        assert_eq!(page["next_after"], cursor, "args={args:?}");
    }
    let resumed: Value = serde_json::from_str(&run(
        &root,
        &["status", "--after", "data.csv", "--limit", "1", "--json"],
    ))
    .unwrap();
    assert_eq!(resumed["changes"].as_array().unwrap().len(), 1);

    let preview0 = invoke(&root, &["preview", "--limit", "0", "--json"]);
    assert_eq!(preview0.status.code(), Some(3));
    let page: Value = serde_json::from_slice(&preview0.stdout).unwrap();
    let entries = page["entries"].as_array().unwrap();
    assert!(
        entries.iter().all(|e| e["action"] == "refuse"),
        "zero preview page must list only refusals: {page}"
    );
    assert!(entries.iter().any(|e| e["path"] == ".env"));
    assert_eq!(page["truncated"], true);
    assert_eq!(page["next_after"], "");
}
#[test]
fn oversized_working_file_in_text_diff_hints_inspect_not_restore() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    fs::write(root.join("grow.txt"), "small\n").unwrap();
    run(&root, &["snapshot", "-m", "small"]);
    let big = "x".repeat(1024 * 1024 + 10);
    fs::write(root.join("grow.txt"), &big).unwrap();
    fs::write(root.join("unsaved.txt"), &big).unwrap();
    for path in ["grow.txt", "unsaved.txt"] {
        let output = invoke(&root, &["diff", "1", "--text", "--path", path, "--json"]);
        assert_eq!(output.status.code(), Some(1), "path={path}");
        let err: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(err["error"]["reason"], "file_too_large", "path={path}");
        assert_eq!(
            err["error"]["hint"], "Inspect the working file directly.",
            "path={path}"
        );
    }
    // A saved oversized file keeps the external-restore hint.
    run(&root, &["snapshot", "-m", "big"]);
    let output = invoke(
        &root,
        &["diff", "1", "2", "--text", "--path", "grow.txt", "--json"],
    );
    assert_eq!(output.status.code(), Some(1));
    let err: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(
        err["error"]["hint"],
        "Restore the file to a fresh path outside the pipeline."
    );
}

#[test]
fn config_pattern_and_size_errors_have_stable_reasons() {
    let (_scratch, root) = fixture();
    run(&root, &["init", "--no-graph"]);
    fs::write(root.join("onedp.json"), "{\"include\":[\"{bad\"]}\n").unwrap();
    for args in [&["preview", "--json"][..], &["snapshot", "--json"][..]] {
        let output = invoke(&root, args);
        assert_eq!(output.status.code(), Some(1), "args={args:?}");
        let err: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(
            err["error"]["reason"], "invalid_config",
            "args={args:?} err={err}"
        );
        assert_eq!(
            err["error"]["message"],
            "invalid capture pattern in ignore rules or onedp.json"
        );
    }

    let mut big = String::from("{\"command\":[],\"include\":[]}");
    big.push_str(&" ".repeat(65537 - big.len()));
    fs::write(root.join("onedp.json"), big).unwrap();
    for args in [&["preview", "--json"][..], &["snapshot", "--json"][..]] {
        let output = invoke(&root, args);
        assert_eq!(output.status.code(), Some(1), "args={args:?}");
        let err: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(
            err["error"]["reason"], "size_limit",
            "args={args:?} err={err}"
        );
        assert_eq!(err["error"]["message"], "onedp.json exceeds 64 KiB");
    }

    fs::write(root.join("onedp.json"), "{\"command\":[]}\n").unwrap();
    let big = vec![b'x'; (1 << 20) + 1];
    for name in [".onedpignore", ".gitignore"] {
        for (contents, reason, message) in [
            (
                b"{bad\n".to_vec(),
                "invalid_config",
                "invalid capture pattern in ignore rules or onedp.json".to_owned(),
            ),
            (
                b"a\xff\n".to_vec(),
                "invalid_config",
                "stream did not contain valid UTF-8".to_owned(),
            ),
            (
                big.clone(),
                "size_limit",
                format!("ignore file {name:?} exceeds 1 MiB"),
            ),
        ] {
            fs::write(root.join(name), contents).unwrap();
            for args in [&["preview", "--json"][..], &["snapshot", "--json"][..]] {
                let output = invoke(&root, args);
                assert_eq!(output.status.code(), Some(1), "name={name} args={args:?}");
                let err: Value = serde_json::from_slice(&output.stderr).unwrap();
                assert_eq!(
                    err["error"]["reason"], reason,
                    "name={name} args={args:?} err={err}"
                );
                assert_eq!(
                    err["error"]["message"], message,
                    "name={name} args={args:?}"
                );
            }
        }
        fs::remove_file(root.join(name)).unwrap();
    }
}

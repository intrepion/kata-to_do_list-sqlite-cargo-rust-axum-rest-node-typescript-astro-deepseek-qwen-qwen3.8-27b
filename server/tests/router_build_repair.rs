use std::path::{Path, PathBuf};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::Value;
use todo_server::{handlers::Clock, router, state::AppState, Db};
use tower::ServiceExt;

struct FixedClock;
impl Clock for FixedClock {
    fn now_iso(&self) -> String { "2026-06-15T12:00:00Z".into() }
}

#[tokio::test]
async fn documented_todo_route_uses_shared_database_and_clock() {
    let db = Db::open(Path::new(":memory:")).unwrap();
    let app = router(AppState::new(db, FixedClock, PathBuf::new(), false));
    for (title, expected_id) in [("First", 1), ("Second", 2)] {
        let response = app.clone().oneshot(
            Request::post("/api/todos")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::json!({"title": title}).to_string())).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(),8192).await.unwrap()).unwrap();
        assert_eq!(body["id"], expected_id);
        assert_eq!(body["title"], title);
        assert_eq!(body["created_at"], "2026-06-15T12:00:00Z");
    }
    let response = app.oneshot(Request::get("/api/todos/2").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(),8192).await.unwrap()).unwrap();
    assert_eq!(body["title"], "Second");
}

async fn call(app: &axum::Router, method: &str, path: &str, data: Option<Value>) -> (StatusCode, String) {
    let mut request = Request::builder().method(method).uri(path);
    if data.is_some() {
        request = request.header("content-type", "application/json");
    }
    let body = data.map_or_else(Body::empty, |v| Body::from(v.to_string()));
    let response = app.clone().oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn make_app(dev: bool, web_index: PathBuf) -> axum::Router {
    router(AppState::new(Db::open(Path::new(":memory:")).unwrap(), FixedClock, web_index, dev))
}

#[tokio::test]
async fn patch_filters_deletion_and_error_responses() {
    use serde_json::json;
    let app = make_app(false, PathBuf::new());
    for (key, expected) in [("filter=bogus", StatusCode::BAD_REQUEST), ("filter=done", StatusCode::OK)] {
        assert_eq!(call(&app, "GET", &format!("/api/todos?{key}"), None).await.0, expected);
    }
    for invalid in [json!({}), json!({"title": ""}), json!({"title": "x".repeat(201)}),
                    json!({"title": "valid", "description": "x".repeat(2001)})] {
        assert_eq!(call(&app, "POST", "/api/todos", Some(invalid)).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(call(&app, "POST", "/api/todos", Some(json!({"title":"A","description":"detail"}))).await.0, StatusCode::CREATED);
    for invalid in [json!([]), json!({}), json!({"title":null}), json!({"title":42}),
                    json!({"title":""}), json!({"description":42}), json!({"description":"x".repeat(2001)}),
                    json!({"status":"wrong"}), json!({"status":true})] {
        assert_eq!(call(&app, "PATCH", "/api/todos/1", Some(invalid)).await.0, StatusCode::BAD_REQUEST);
    }
    let (status, body) = call(&app, "PATCH", "/api/todos/1", Some(json!({"title":"Renamed","description":null,"status":"done"}))).await;
    assert_eq!(status, StatusCode::OK);
    let todo: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(todo["title"], "Renamed");
    assert_eq!(todo["status"], "done");
    assert!(todo.get("description").is_none());
    for (url, count) in [("/api/todos",1), ("/api/todos?filter=done",1), ("/api/todos?filter=active",0)] {
        let (status, body) = call(&app, "GET", url, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_str::<Vec<Value>>(&body).unwrap().len(), count);
    }
    assert_eq!(call(&app, "PATCH", "/api/todos/99", Some(json!({"title":"Missing"}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&app, "PUT", "/api/todos/1", None).await.0, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(call(&app, "DELETE", "/api/todos/1", None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&app, "GET", "/api/todos/1", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&app, "DELETE", "/api/todos/1", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&app, "GET", "/api/missing", None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn fallback_obeys_run_mode_without_serving_api_errors_as_html() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/index.html");
    let app = make_app(true, fixture.clone());
    let (status, body) = call(&app, "GET", "/browser-route", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Local coverage fixture"));
    assert_eq!(call(&app, "GET", "/api/unknown", None).await.0, StatusCode::NOT_FOUND);
    let missing = make_app(true, fixture.with_file_name("intentionally-absent.html"));
    assert_eq!(call(&missing, "GET", "/browser-route", None).await.0, StatusCode::NOT_FOUND);
    let release = make_app(false, fixture);
    assert_eq!(call(&release, "GET", "/browser-route", None).await.0, StatusCode::NOT_FOUND);
}

#[test]
fn cli_reports_invalid_binding_without_starting_a_server() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_todo-server"))
        .args(["--db", ":memory:", "--addr", "127.0.0.1:not-a-port"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("binding 127.0.0.1:not-a-port"));
}

#[tokio::test]
async fn sqlite_persists_across_reopen_and_partial_patches_keep_other_fields() {
    use serde_json::json;
    let scratch = std::env::temp_dir().join(format!("qwen-todos-reopen-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir(&scratch).unwrap();
    let database = scratch.join("data").join("todos.sqlite");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_todo-server"))
        .arg("--db").arg(&database)
        .args(["--addr", "127.0.0.1:not-a-port"])
        .output().unwrap();
    assert!(database.is_file(), "server did not initialize its SQLite file");
    assert!(!output.status.success());
    let open = || router(AppState::new(Db::open(&database).unwrap(), FixedClock, PathBuf::new(), false));
    let app = open();
    assert_eq!(call(&app, "POST", "/api/todos", Some(json!({"title":"Persist","description":"Original"}))).await.0, StatusCode::CREATED);
    for update in [json!({"description":"Updated"}), json!({"status":"done"}), json!({"status":"active"})] {
        assert_eq!(call(&app, "PATCH", "/api/todos/1", Some(update)).await.0, StatusCode::OK);
    }
    drop(app);
    let reopened = open();
    let (status, body) = call(&reopened, "GET", "/api/todos/1", None).await;
    assert_eq!(status, StatusCode::OK);
    let todo: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(todo["title"], "Persist");
    assert_eq!(todo["description"], "Updated");
    assert_eq!(todo["status"], "active");
    assert!(Db::open(&database.join("impossible-child.sqlite")).is_err());
    drop(reopened);
    for path in [&database, &database.with_extension("sqlite-wal"), &database.with_extension("sqlite-shm")] {
        if path.is_file() { std::fs::remove_file(path).unwrap(); }
    }
    std::fs::remove_dir(database.parent().unwrap()).unwrap();
    std::fs::remove_dir(scratch).unwrap();
}

#[tokio::test]
async fn system_clock_returns_utc_and_explicit_all_includes_active_and_completed() {
    use serde_json::json;
    use todo_server::handlers::{format_ts, SystemClock};

    let app = router(AppState::new(
        Db::open(Path::new(":memory:")).unwrap(),
        SystemClock,
        PathBuf::new(),
        false,
    ));
    let (status, body) = call(
        &app,
        "POST",
        "/api/todos",
        Some(json!({"title": "Clock check"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let todo: Value = serde_json::from_str(&body).unwrap();
    let created = todo["created_at"].as_str().unwrap();
    assert!(created.ends_with('Z'), "{created}");
    assert_eq!(created, todo["updated_at"].as_str().unwrap());
    let stamp = chrono::DateTime::parse_from_rfc3339(created).unwrap();
    assert_eq!(stamp.timestamp_subsec_nanos(), 0);
    assert_eq!(format_ts(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_ts(i64::MAX as u64), "1970-01-01T00:00:00Z");

    assert_eq!(
        call(
            &app,
            "POST",
            "/api/todos",
            Some(json!({"title": "Already finished"}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        call(
            &app,
            "PATCH",
            "/api/todos/2",
            Some(json!({"status": "done"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, body) = call(&app, "PATCH", "/api/todos/1", Some(json!({"status": null}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("omit the key to leave it unchanged"));
    let (status, body) = call(&app, "GET", "/api/todos?filter=all", None).await;
    assert_eq!(status, StatusCode::OK);
    let all: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(
        all.iter()
            .map(|todo| todo["status"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["done", "active"]
    );
}

#[test]
fn cli_does_not_replace_a_file_that_blocks_the_database_parent() {
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let root = std::env::temp_dir().join(format!(
        "qwen-todo-path-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let root = Scratch(root);
    let existing = root.0.join("parent-file");
    std::fs::write(&existing, b"preserve me").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_todo-server"))
        .arg("--db")
        .arg(existing.join("todos.sqlite"))
        .args(["--addr", "127.0.0.1:0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("creating db dir"));
    assert_eq!(std::fs::read(&existing).unwrap(), b"preserve me");
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "qwen-todos-fixture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_reports_a_database_unavailable_at_the_requested_path() {
    let scratch = Scratch::new();
    for path in [Path::new("."), scratch.0.ancestors().last().unwrap()] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_todo-server"))
            .current_dir(&scratch.0)
            .env_remove("RUST_LOG")
            .arg("--db")
            .arg(path)
            .args(["--addr", "127.0.0.1:0"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains(&format!("opening {}:", path.display())));
        assert!(scratch.0.is_dir());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("listening"));
    }
}

#[test]
fn sqlite_reports_an_incompatible_schema_without_replacing_data() {
    let scratch = Scratch::new();
    let path = scratch.0.join("legacy.sqlite");
    let original = rusqlite::Connection::open(&path).unwrap();
    original
        .execute_batch("CREATE TABLE todos (old_title TEXT); INSERT INTO todos VALUES ('keep');")
        .unwrap();

    let Err(error) = Db::open(&path) else {
        panic!("an incompatible schema must not silently start");
    };
    assert!(matches!(error, todo_server::db::DbError::Internal(_)));
    let retained: String = original
        .query_row("SELECT old_title FROM todos", [], |row| row.get(0))
        .unwrap();
    assert_eq!(retained, "keep");
}

#[tokio::test]
async fn unreadable_legacy_status_is_a_database_error_not_a_missing_todo() {
    let scratch = Scratch::new();
    let path = scratch.0.join("legacy.sqlite");
    let legacy = rusqlite::Connection::open(&path).unwrap();
    legacy
        .execute_batch(
            "CREATE TABLE todos (
            id INTEGER PRIMARY KEY, title TEXT NOT NULL, description TEXT,
            status TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
        );
        INSERT INTO todos VALUES (1, 'Legacy todo', NULL, 'archived', 'old', 'old');",
        )
        .unwrap();
    let app = router(AppState::new(
        Db::open(&path).unwrap(),
        FixedClock,
        PathBuf::new(),
        false,
    ));

    let (status, body) = call(&app, "GET", "/api/todos/1", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_string());
    assert_eq!(
        call(&app, "GET", "/api/todos/2", None).await.0,
        StatusCode::NOT_FOUND
    );
    let status: String = legacy
        .query_row("SELECT status FROM todos WHERE id=1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(status, "archived");
}

#[tokio::test]
async fn public_error_envelope_serializes_code_and_message() {
    use axum::response::IntoResponse;
    let response = todo_server::error_envelope("not_found", "todo not found").into_response();
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        serde_json::json!({"error":{"code":"not_found","message":"todo not found"}})
    );
}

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

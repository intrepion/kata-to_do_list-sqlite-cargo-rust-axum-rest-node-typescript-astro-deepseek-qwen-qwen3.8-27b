use std::path::PathBuf;
use std::sync::Arc;

use crate::handlers::Clock;
use crate::Db;

/// Shared, cloneable state for Axum handlers.
#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub clock: Arc<dyn Clock + Send + Sync>,
    pub web_index: PathBuf,
    pub dev: bool,
}

impl AppState {
    pub fn new(db: Db, clock: impl Clock + Send + Sync + 'static, web_index: PathBuf, dev: bool) -> Self {
        Self { db, clock: Arc::new(clock), web_index, dev }
    }
}
